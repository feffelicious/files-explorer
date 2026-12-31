//! Makes all kinds of changes to files in a folder of its own.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant, SystemTime};

/// Files that are created now and then, to see how long the news takes.
#[derive(Default)]
pub struct Probes(Mutex<Known>);

#[derive(Default)]
struct Known {
    waiting: Vec<(String, Instant)>,
    times: Vec<Duration>,
}

impl Probes {
    fn sent(&self, name: String) {
        self.0.lock().unwrap().waiting.push((name, Instant::now()));
    }

    /// Takes the names of all files that there is news of.
    pub fn arrived(&self, names: &[u8]) {
        let mut known = self.0.lock().unwrap();
        let Known { waiting, times } = &mut *known;
        waiting.retain(|(name, since)| {
            let there = names.windows(name.len()).any(|w| w == name.as_bytes());
            if there {
                times.push(since.elapsed());
            }
            !there
        });
    }

    /// Leaves out what came in so far.
    pub fn start_timing(&self) {
        self.0.lock().unwrap().times.clear();
    }

    pub fn missing(&self) -> usize {
        self.0.lock().unwrap().waiting.len()
    }

    pub fn summary(&self) -> String {
        let known = self.0.lock().unwrap();
        let mut times: Vec<f64> = known.times.iter().map(|t| t.as_secs_f64() * 1e3).collect();
        times.sort_by(f64::total_cmp);
        let middle = times.get(times.len() / 2).copied().unwrap_or(f64::NAN);
        let last = times.last().copied().unwrap_or(f64::NAN);
        let missing = known.waiting.len();
        format!(
            "Of {} files the news came {middle:.0} ms after they were closed, {last:.0} at most. Of {missing} it never came",
            times.len()
        )
    }
}

pub struct Stir {
    base: PathBuf,
    files: Vec<PathBuf>,
    folders: Vec<PathBuf>,
    random: u64,
    named: u32,
    steps: u32,
    failed: u32,
    first_failure: Option<String>,
    /// Never sets the date of a file with several names back. Whoever only looks
    /// into folders takes the latest date, as the other names have old ones.
    pub links_keep_dates: bool,
}

/// Whether a file has, or had, several names. It is part of the name here.
fn had_links(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    name.contains(".link") || name.starts_with("many-names")
}

impl Stir {
    pub fn new(folder: &Path) -> io::Result<Self> {
        let base = folder.join(format!("fxbench-changes-{}", std::process::id()));
        fs::create_dir(&base)?;
        Ok(Self {
            folders: vec![base.clone()],
            base,
            files: Vec::new(),
            random: 0x9E37_79B9_7F4A_7C15,
            named: 0,
            steps: 0,
            failed: 0,
            first_failure: None,
            links_keep_dates: false,
        })
    }

    pub fn name(&self) -> String {
        self.base.file_name().unwrap_or_default().to_string_lossy().into_owned()
    }

    /// Deletes the folder and everything in it.
    pub fn remove(&self) {
        if self.base.exists()
            && let Err(e) = fs::remove_dir_all(&self.base)
        {
            eprintln!("could not delete {}: {e}", self.base.display());
        }
    }

    pub fn summary(&self) -> String {
        let failure = self.first_failure.as_deref().map(|f| format!(", the first: {f}")).unwrap_or_default();
        format!("Made {} changes. {} did not work{failure}", self.steps, self.failed)
    }

    fn below(&mut self, n: usize) -> usize {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        (self.random % n.max(1) as u64) as usize
    }

    fn new_name(&mut self, end: &str) -> String {
        self.named += 1;
        let long = if self.below(5) == 0 { "x".repeat(20 + self.below(150)) } else { String::new() };
        format!("{long}{}{end}", self.named)
    }

    fn folder(&mut self) -> PathBuf {
        let i = self.below(self.folders.len());
        self.folders[i].clone()
    }

    fn file(&mut self) -> Option<PathBuf> {
        let i = self.below(self.files.len());
        self.files.get(i).cloned()
    }

    /// Small ones fit into their record, the others do not.
    fn contents(&mut self) -> Vec<u8> {
        let most = [0, 100, 1000, 20_000, 300_000][self.below(5)];
        vec![b'a'; self.below(most + 1)]
    }

    pub fn run(&mut self, stop: &AtomicBool, probes: &Probes) {
        if let Err(e) = self.peculiar() {
            self.note("peculiar files", &e);
        }
        while !stop.load(Relaxed) {
            self.steps += 1;
            if self.steps.is_multiple_of(200) {
                let name = format!("probe-{}-", self.steps);
                // Nothing else happens to these, so there must be news of all of them.
                if fs::write(self.base.join(&name), b"now").is_ok() {
                    probes.sent(name);
                }
            }
            let kind = self.below(16);
            if let Err(e) = self.step(kind) {
                self.note(&format!("kind {kind}"), &e);
            }
            // Some hundred a second, with pauses that let the other side catch up.
            if self.below(40) == 0 {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        // Do not leave with a change still on its way.
        std::thread::sleep(Duration::from_millis(100));
    }

    fn note(&mut self, what: &str, e: &io::Error) {
        self.failed += 1;
        self.first_failure.get_or_insert_with(|| format!("{what}, {e}"));
    }

    fn step(&mut self, kind: usize) -> io::Result<()> {
        // Keeps the number of files about the same after a while.
        let kind = if self.files.len() > 3000 && kind < 4 { 9 } else { kind };
        match kind {
            0..=3 => {
                let path = self.folder().join(self.new_name(".txt"));
                fs::write(&path, self.contents())?;
                self.files.push(path);
            }
            4 => {
                if let Some(path) = self.file() {
                    OpenOptions::new().append(true).open(path)?.write_all(&self.contents())?;
                }
            }
            5 => {
                if let Some(path) = self.file() {
                    let len = self.below(5000) as u64;
                    OpenOptions::new().write(true).open(path)?.set_len(len)?;
                }
            }
            6 | 7 => {
                let i = self.below(self.files.len());
                if let Some(from) = self.files.get(i).cloned() {
                    let folder = if kind == 6 { from.parent().unwrap().to_owned() } else { self.folder() };
                    let end = if had_links(&from) { ".link.renamed" } else { ".renamed" };
                    let to = folder.join(self.new_name(end));
                    fs::rename(from, &to)?;
                    self.files[i] = to;
                }
            }
            8 => {
                let path = self.folder().join(self.new_name(""));
                fs::create_dir(&path)?;
                self.folders.push(path);
            }
            9 => {
                if !self.files.is_empty() {
                    let i = self.below(self.files.len());
                    fs::remove_file(&self.files[i])?;
                    self.files.swap_remove(i);
                }
            }
            10 => {
                let from = self.folder();
                let to = self.folder().join(self.new_name(".moved"));
                if from == self.base || to.starts_with(&from) || to.as_os_str().len() > 230 {
                    return Ok(());
                }
                fs::rename(&from, &to)?;
                for path in self.files.iter_mut().chain(&mut self.folders) {
                    if let Ok(rest) = path.strip_prefix(&from) {
                        *path = if rest.as_os_str().is_empty() { to.clone() } else { to.join(rest) };
                    }
                }
            }
            11 if self.below(4) == 0 => {
                let path = self.folder();
                if path != self.base {
                    self.files.retain(|p| !p.starts_with(&path));
                    self.folders.retain(|p| !p.starts_with(&path));
                    fs::remove_dir_all(path)?;
                }
            }
            12 => {
                let i = self.below(self.files.len());
                if let Some(mut path) = self.files.get(i).cloned() {
                    if !had_links(&path) {
                        let new = path.with_file_name(self.new_name(".first.link"));
                        fs::rename(&path, &new)?;
                        self.files[i].clone_from(&new);
                        path = new;
                    }
                    let link = self.folder().join(self.new_name(".link"));
                    fs::hard_link(path, &link)?;
                    self.files.push(link);
                }
            }
            13 => {
                if let Some(path) = self.file() {
                    let mut stream = path.into_os_string();
                    stream.push(":extra");
                    fs::write(stream, self.contents())?;
                }
            }
            14 => {
                if let Some(path) = self.file().filter(|p| !(self.links_keep_dates && had_links(p))) {
                    let time = SystemTime::now() - Duration::from_secs(self.below(1 << 27) as u64);
                    OpenOptions::new().write(true).open(path)?.set_modified(time)?;
                }
            }
            15 if self.below(20) == 0 => {
                if let Some(path) = self.file() {
                    let how: &[&str] = [&["/c"][..], &["/c", "/exe:lzx"], &["/u"]][self.below(3)];
                    Command::new("compact").args(how).arg("/q").arg(path).output()?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Files that need several records.
    fn peculiar(&mut self) -> io::Result<()> {
        // So many names that even the list of the records does not fit into one.
        let path = self.base.join("many-names");
        fs::write(&path, b"one file")?;
        for i in 0..1000 {
            let link = self.base.join(format!("many-names-{}-{i}", "x".repeat(60)));
            fs::hard_link(&path, &link)?;
            if i % 3 == 0 {
                self.files.push(link);
            }
        }
        // Two files that grow in turns end up in many pieces.
        let paths = [self.base.join("pieces-1"), self.base.join("pieces-2")];
        let mut files = [File::create(&paths[0])?, File::create(&paths[1])?];
        for _ in 0..400 {
            for file in &mut files {
                file.write_all(&[b'p'; 4096])?;
                file.sync_data()?;
            }
        }
        self.files.extend(paths);
        // Large, but nearly all of it is missing.
        let path = self.base.join("sparse");
        fs::write(&path, vec![b's'; 1 << 20])?;
        for args in [&["setflag"][..], &["setrange"]] {
            let range = if args == ["setrange"] { &["65536", "786432"][..] } else { &[] };
            Command::new("fsutil").arg("sparse").args(args).arg(&path).args(range).output()?;
        }
        self.files.push(path);
        Ok(())
    }

    /// A file that takes up less than it holds, but only once Windows has written it.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn compressed(&self) -> io::Result<&'static str> {
        const NAME: &str = "compressed-later";
        let path = self.base.join(NAME);
        File::create(&path)?;
        Command::new("compact").args(["/c", "/q"]).arg(&path).output()?;
        OpenOptions::new().append(true).open(path)?.write_all(&vec![b'a'; 1 << 20])?;
        Ok(NAME)
    }

    /// Small files, a thousand in each folder.
    pub fn create_many(&mut self, count: u32) -> io::Result<()> {
        for start in (0..count).step_by(1000) {
            let folder = self.base.join(format!("many-{start}"));
            fs::create_dir(&folder)?;
            for i in start..count.min(start + 1000) {
                fs::write(folder.join(format!("{i}.txt")), b"small")?;
            }
        }
        Ok(())
    }
}
