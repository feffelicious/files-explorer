//! A made-up Windows drive with a believable shape: a few huge files, many
//! small ones, and the usual suspects. The same on every run.

use crate::disk::Disk;
use fx_index::model::Model;
use fx_index::{NONE, Tree};
use fx_ntfs::{Batch, FILE_ATTRIBUTE_DIRECTORY, FileEntry, Link, ROOT_RECORD};
use fx_volume::journal::{Changes, Position};
use std::collections::VecDeque;

pub const KB: u64 = 1 << 10;
pub const MB: u64 = 1 << 20;
pub const GB: u64 = 1 << 30;

pub struct Maker {
    pub batch: Batch,
    next: u32,
    rng: u64,
}

impl Maker {
    /// With the root in it.
    #[cfg(target_os = "macos")]
    pub fn new() -> (Self, u32) {
        let mut new = Self { batch: Batch::default(), next: ROOT_RECORD, rng: 0x9E37_79B9_7F4A_7C15 };
        let root = new.add(ROOT_RECORD, ".", 0, true);
        new.next = 24;
        (new, root)
    }

    /// Files and folders so far.
    #[cfg(target_os = "macos")]
    pub fn count(&self) -> u64 {
        self.batch.files.len() as u64
    }

    fn random(&mut self) -> u64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.random() % n.max(1)
    }

    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.below(from.len() as u64) as usize]
    }

    /// Sizes spread evenly over orders of magnitude, as real files roughly are.
    fn size(&mut self, from: u64, to: u64) -> u64 {
        let t = self.below(1 << 20) as f64 / (1u64 << 20) as f64;
        (from as f64 * (to as f64 / from as f64).powf(t)) as u64
    }

    fn add(&mut self, parent: u32, name: &str, size: u64, dir: bool) -> u32 {
        let record = self.next;
        self.next += 1;
        // Between 2015 and 2026, more of them recent.
        let age = self.below(4000) * self.below(4000) / 4000;
        let modified = (NOW / 864_000_000_000 - age) * 864_000_000_000 - self.below(864_000_000_000);
        self.batch.files.push(FileEntry {
            record,
            sequence: 1,
            is_dir: dir,
            attributes: if dir { FILE_ATTRIBUTE_DIRECTORY } else { 0x20 },
            modified,
            size,
            allocated: if size < 700 { 0 } else { size.next_multiple_of(4096) },
        });
        self.batch.links.push(Link {
            record,
            parent,
            parent_sequence: 1,
            name_len: name.len() as u16,
            name_offset: self.batch.names.len() as u32,
        });
        self.batch.names.extend_from_slice(name.as_bytes());
        record
    }

    pub fn dir(&mut self, parent: u32, name: &str) -> u32 {
        self.add(parent, name, 0, true)
    }

    /// Finds or makes the folder with this path.
    pub fn path(&mut self, root: u32, path: &str) -> u32 {
        path.split('/').fold(root, |at, name| {
            let b = &self.batch;
            let start = |l: &Link| l.name_offset as usize;
            let is_it = |l: &&Link| {
                l.parent == at && b.names[start(l)..start(l) + usize::from(l.name_len)] == *name.as_bytes()
            };
            let known = b.links.iter().find(is_it).map(|l| l.record);
            known.unwrap_or_else(|| self.dir(at, name))
        })
    }

    pub fn file(&mut self, parent: u32, name: &str, size: u64) {
        self.add(parent, name, size, false);
    }

    /// `count` files spread over nested folders below `parent`.
    pub fn scatter(&mut self, parent: u32, count: u64, words: &[&str], ext: &[&str], from: u64, to: u64) {
        let mut folders = vec![parent];
        for i in 0..count {
            if self.below(8) == 0 {
                // Mostly near the top, so that the tree is a handful of levels deep.
                let len = folders.len() as u64;
                let up = folders[(self.below(len) * self.below(len) / len) as usize];
                let name = format!("{}{}", self.pick(words), self.below(100));
                folders.push(self.dir(up, &name));
                continue;
            }
            let recent = (folders.len() as u64).min(6);
            let at = folders[folders.len() - 1 - self.below(recent) as usize];
            let name = format!("{}-{i}.{}", self.pick(words), self.pick(ext));
            let size = self.size(from, to);
            self.file(at, &name, size);
        }
    }
}

/// The made-up drive while someone uses it: a download, a program that writes
/// and deletes small files, and now and then a folder of videos that comes and goes.
pub struct Busy {
    model: Model,
    user: u32,
    downloads: u32,
    temp: u32,
    /// How far the changes were passed on.
    seen: usize,
    steps: usize,
    download: Option<(u32, u64)>,
    small: VecDeque<u32>,
    videos: Option<u32>,
}

impl Busy {
    pub fn new(target: u32) -> Self {
        let model = Model::of(&batch(target), NOW, 1);
        let find = |path: &[&str]| {
            path.iter().try_fold(ROOT_RECORD, |at, name| model.find(at, name)).expect("is there")
        };
        let user = find(&["Users", "Anna"]);
        let downloads = find(&["Users", "Anna", "Downloads"]);
        let temp = find(&["Users", "Anna", "AppData", "Local", "Temp"]);
        Self {
            model,
            user,
            downloads,
            temp,
            seen: 0,
            steps: 0,
            download: None,
            small: VecDeque::new(),
            videos: None,
        }
    }

    /// What has changed after a quarter of a second.
    pub fn next(&mut self) -> Changes {
        let (model, user, downloads, temp) = (&mut self.model, self.user, self.downloads, self.temp);
        self.steps += 1;
        let (file, size) = *self.download.get_or_insert_with(|| {
            (model.create(downloads, &format!("backup {}.zip.part", self.steps), false, 0), 0)
        });
        let size = size + 150 * MB + model.below(100 << 20) as u64;
        model.resize(file, size);
        self.download = Some((file, size));
        if size > 20 * GB {
            model.rename(file, downloads, &format!("backup {}.zip", self.steps));
            self.download = None;
        }
        for i in 0..model.below(20) {
            let size = 1 << model.below(24);
            self.small.push_back(model.create(temp, &format!("{}-{i}.tmp", self.steps), false, size));
        }
        while self.small.len() > 100 {
            model.delete(self.small.pop_front().expect("has some"));
        }
        if self.steps.is_multiple_of(16) {
            if let Some(videos) = self.videos.take() {
                model.delete(videos);
            } else {
                let folder = model.create(user, &format!("Export {}", self.steps), true, 0);
                for i in 1..=8 {
                    model.create(folder, &format!("clip {i}.mp4"), false, 4 * GB / i);
                }
                self.videos = Some(folder);
            }
        }
        let (records, now) = model.changes(self.seen..model.end());
        self.seen = model.end();
        Changes { records, now, position: Position { journal: 1, next: self.seen as u64 }, up_to_date: true }
    }
}

/// 2026-12-29 as a FILETIME: ages stay the same whenever this runs.
pub const NOW: u64 = 155_590 * 864_000_000_000;

pub fn disk(target: u32) -> Disk {
    let mut disk = Disk::new("C:".into(), tree(target), NOW);
    let used = disk.bytes(disk.tree.root);
    disk.capacity = Some((used + 118 * GB, used));
    disk
}

/// How the made-up drive was so many days before it was as in `now`, which has
/// no small files.
pub fn past(now: &Tree, days: u64) -> Tree {
    let mut then = Past(now.without_small(0));
    let Some(user) = then.find(&["Users", "Anna"]) else { return then.0 };
    let long_ago = |day: u64| days >= day;
    if long_ago(6) {
        then.remove(&["Program Files (x86)", "Game Library", "Castle Keeper II"]);
        let library = then.find(&["Program Files (x86)", "Game Library"]);
        let game = then.add(library, "Iron Valley", 0, true);
        for i in 0..12 {
            then.add(game, &format!("level{i:02}.pak"), 5 * GB + i * 40 * MB, false);
        }
    }
    if long_ago(40) {
        then.remove(&["Users", "Anna", "Projects", "dashboard"]);
    }
    // What came one after the other: a video every few days, and downloads.
    for (folder, every) in [("Videos", 3), ("Downloads", 2), ("Pictures", 1)] {
        let Some(folder) = then.0.children(user).find(|&n| then.0.name(n) == folder.as_bytes()) else {
            continue;
        };
        let mut files = then.files(folder);
        files.sort_by_key(|&n| std::cmp::Reverse(then.0.modified[n as usize]));
        files.into_iter().take((days / every) as usize).for_each(|n| then.take_out(n));
    }
    // Where it was before it went to the videos.
    let films = then.find(&["Users", "Anna", "Videos", "2024"]).map_or(Vec::new(), |at| then.files(at));
    let film = films.into_iter().max_by_key(|&n| then.0.allocated[n as usize]);
    if let (Some(film), true) = (film, long_ago(3)) {
        let downloads = then.find(&["Users", "Anna", "Downloads"]);
        let (name, bytes) = (then.0.name(film).to_vec(), then.0.allocated[film as usize]);
        let (record, sequence) = (then.0.record[film as usize], then.0.sequence[film as usize]);
        then.take_out(film);
        if let Some(n) = then.add(downloads, &String::from_utf8_lossy(&name), bytes, false) {
            (then.0.record[n as usize], then.0.sequence[n as usize]) = (record, sequence);
        }
    }
    if long_ago(2) {
        let downloads = then.find(&["Users", "Anna", "Downloads"]);
        then.add(downloads, "Installation image.iso", 5 * GB + 700 * MB, false);
    }
    let images = ["Program Files", "Virtual Machine Images", "Linux build server.vhdx"];
    if let Some(image) = then.find(&images) {
        then.resize(image, -((days * 260 * MB).min(38 * GB) as i64));
    }
    let cache = then.find(&["Users", "Anna", "AppData", "Local", "Browser"]);
    if let Some(cache) = cache {
        let less = then.0.allocated[cache as usize] / 200 * days.min(30);
        then.resize(cache, -(less as i64));
    }
    // Leaves out what was taken out.
    then.0.without_small(0)
}

/// Changes a tree, and keeps the sizes of folders right.
struct Past(Tree);

impl Past {
    fn find(&self, path: &[&str]) -> Option<u32> {
        let step = |at, name: &&str| self.0.children(at).find(|&n| self.0.name(n) == name.as_bytes());
        path.iter().try_fold(self.0.root, step)
    }

    fn files(&self, folder: u32) -> Vec<u32> {
        let (mut files, mut todo) = (Vec::new(), vec![folder]);
        while let Some(n) = todo.pop() {
            for c in self.0.children(n) {
                if self.0.is_dir(c) { todo.push(c) } else { files.push(c) }
            }
        }
        files
    }

    fn resize(&mut self, mut node: u32, by: i64) {
        while node != NONE {
            let bytes = &mut self.0.allocated[node as usize];
            *bytes = bytes.saturating_add_signed(by);
            node = self.0.parent[node as usize];
        }
    }

    fn remove(&mut self, path: &[&str]) {
        if let Some(node) = self.find(path) {
            self.take_out(node);
        }
    }

    fn take_out(&mut self, node: u32) {
        let bytes = self.0.allocated[node as usize];
        self.resize(node, -(bytes as i64));
        let folder = self.0.parent[node as usize];
        let left: Vec<u32> = self.0.children(folder).filter(|&n| n != node).collect();
        self.0.first_child[folder as usize] = NONE;
        for n in left.into_iter().rev() {
            self.0.next_sibling[n as usize] = std::mem::replace(&mut self.0.first_child[folder as usize], n);
        }
        self.0.parent[node as usize] = NONE;
    }

    fn add(&mut self, folder: Option<u32>, name: &str, bytes: u64, dir: bool) -> Option<u32> {
        let folder = folder?;
        let tree = &mut self.0;
        let node = tree.len() as u32;
        tree.parent.push(folder);
        tree.first_child.push(NONE);
        tree.next_sibling.push(std::mem::replace(&mut tree.first_child[folder as usize], node));
        tree.name_offset.push(tree.names.len() as u32);
        tree.name_len.push(name.len() as u16);
        tree.names.extend_from_slice(name.as_bytes());
        tree.record.push(NONE - 10 - node);
        tree.sequence.push(1);
        tree.attributes.push(if dir { FILE_ATTRIBUTE_DIRECTORY } else { 0x20 });
        tree.modified.push(NOW);
        tree.size.push(bytes);
        tree.allocated.push(0);
        tree.files.push(u32::from(!dir));
        self.resize(node, bytes as i64);
        Some(node)
    }
}

pub fn tree(target: u32) -> Tree {
    Tree::build(vec![batch(target)])
}

/// About `target` files and folders, roughly 800 GB.
pub fn batch(target: u32) -> Batch {
    let mut d = Maker { batch: Batch::default(), next: ROOT_RECORD, rng: 0x9E37_79B9_7F4A_7C15 };
    let root = d.add(ROOT_RECORD, ".", 0, true);
    d.next = 24;
    // Everything that comes in bulk grows with the target; the rest is fixed.
    let n = u64::from(target);
    let code = &["index", "utils", "core", "parser", "types", "client", "helpers", "schema", "main", "state"];
    let dll = &["shell", "net", "crypt", "ui", "media", "kernel", "print", "input", "store", "driver"];

    let windows = d.dir(root, "Windows");
    for (name, share, from, to) in [("System32", 20, 8 * KB, 900 * KB), ("SysWOW64", 40, 8 * KB, 700 * KB)] {
        let at = d.dir(windows, name);
        d.scatter(at, n / share, dll, &["dll", "exe", "mui", "sys", "dat"], from, to);
    }
    let winsxs = d.dir(windows, "WinSxS");
    d.scatter(winsxs, n * 22 / 100, dll, &["dll", "manifest", "mui", "cat", "dll"], 500, 180 * KB);
    let installer = d.dir(windows, "Installer");
    d.scatter(installer, 160, &["package", "patch"], &["msi", "msi", "cab"], MB, 400 * MB);
    let update = d.dir(windows, "SoftwareDistribution");
    d.scatter(update, 90, &["update", "delta"], &["cab", "esd"], MB, 900 * MB);

    let programs = d.dir(root, "Program Files");
    for (i, app) in [
        "Photo Studio",
        "Office Suite",
        "Browser",
        "Video Editor",
        "Mail",
        "Code Editor",
        "3D Modeller",
        "Music Player",
        "Virtual Machines",
        "Drawing Tools",
        "Backup",
        "Notes",
    ]
    .iter()
    .enumerate()
    {
        let at = d.dir(programs, app);
        d.scatter(
            at,
            n / (60 + 25 * i as u64),
            dll,
            &["dll", "exe", "dll", "png", "json", "dat"],
            2 * KB,
            2 * MB,
        );
    }
    let vm = d.dir(programs, "Virtual Machine Images");
    d.file(vm, "Linux build server.vhdx", 46 * GB);
    d.file(vm, "Windows test.vhdx", 31 * GB);

    let x86 = d.dir(root, "Program Files (x86)");
    let library = d.dir(x86, "Game Library");
    for (game, gb) in [
        ("Northern Rally", 78),
        ("Deep Harbour", 52),
        ("Castle Keeper II", 31),
        ("Orbit Freight", 17),
        ("Tiny Farm", 4),
    ] {
        let at = d.dir(library, game);
        let content = d.dir(at, "Content");
        let mut left = gb * GB;
        let mut i = 0;
        while left > gb * GB / 12 {
            let size = (left / 5).min(12 * GB) + d.below(GB / 2);
            d.file(content, &format!("chunk{i:02}.pak"), size);
            left = left.saturating_sub(size);
            i += 1;
        }
        let movies = d.dir(content, "Movies");
        d.scatter(movies, 24, &["intro", "ending", "chapter"], &["mp4", "webm"], 20 * MB, 900 * MB);
        let bin = d.dir(at, "Binaries");
        d.scatter(bin, 120, dll, &["dll", "exe"], 50 * KB, 90 * MB);
    }

    let users = d.dir(root, "Users");
    let user = d.dir(users, "Anna");
    let videos = d.dir(user, "Videos");
    for year in 2021..=2026 {
        let at = d.dir(videos, &format!("{year}"));
        d.scatter(
            at,
            34,
            &["Holiday", "Birthday", "Skiing", "Garden", "Boat trip"],
            &["mp4", "mov"],
            60 * MB,
            2 * GB,
        );
    }
    let recordings = d.dir(videos, "Screen recordings");
    d.scatter(recordings, 40, &["Recording", "Meeting"], &["mkv", "mp4"], 80 * MB, 2 * GB);
    let pictures = d.dir(user, "Pictures");
    for year in 2017..=2026 {
        let at = d.dir(pictures, &format!("{year}"));
        d.scatter(at, n / 3000, &["IMG", "DSC", "Pano"], &["jpg", "jpg", "arw", "png"], 2 * MB, 32 * MB);
    }
    let downloads = d.dir(user, "Downloads");
    d.scatter(
        downloads,
        130,
        &["setup", "invoice", "archive", "manual"],
        &["zip", "exe", "pdf", "iso"],
        100 * KB,
        6 * GB,
    );
    let documents = d.dir(user, "Documents");
    d.scatter(
        documents,
        n / 250,
        &["Report", "Budget", "Letter", "Plan"],
        &["docx", "xlsx", "pdf", "pptx"],
        20 * KB,
        9 * MB,
    );
    let music = d.dir(user, "Music");
    d.scatter(music, n / 1200, &["Track", "Live", "Demo"], &["flac", "mp3", "m4a"], 3 * MB, 45 * MB);
    let appdata = d.dir(user, "AppData");
    let local = d.dir(appdata, "Local");
    let packages = d.dir(local, "Packages");
    d.scatter(
        packages,
        n * 9 / 100,
        &["state", "cache", "data", "entry"],
        &["dat", "bin", "json", "db", "log"],
        400,
        900 * KB,
    );
    let cache = d.dir(local, "Browser");
    d.scatter(cache, n * 6 / 100, &["f_", "data_", "index"], &["bin", "js", "webp", "tmp"], KB, 700 * KB);
    let temp = d.dir(local, "Temp");
    d.scatter(temp, n / 150, &["tmp", "install", "extract"], &["tmp", "log", "cab"], KB, 9 * MB);

    let repos = d.dir(user, "Projects");
    let projects = ["web shop", "dashboard", "mobile app", "home automation", "old website", "experiments"];
    // What the fixed parts did not use up becomes code, mostly other people's.
    let left = n.saturating_sub(d.batch.files.len() as u64 + 40);
    for project in projects {
        let at = d.dir(repos, project);
        let src = d.dir(at, "src");
        d.scatter(src, 400.min(left / 60), code, &["tsx", "css", "json", "md"], 500, 60 * KB);
        let modules = d.dir(at, "node_modules");
        let count = (left / projects.len() as u64).saturating_sub(420);
        d.scatter(modules, count, code, &["js", "js", "map", "json", "md", "tsx"], 300, 90 * KB);
    }

    // What could go, apart from what is there anyway.
    for path in [
        "Users/Anna/AppData/Local/Browser/User Data/Default/Cache/Cache_Data",
        "Users/Anna/AppData/Local/Browser/User Data/Default/Code Cache/js",
        "Users/Anna/AppData/Roaming/Chat/Cache/Cache_Data",
    ] {
        let at = d.path(root, path);
        d.scatter(at, 260, &["f_", "data_"], &["bin", "js"], 40 * KB, 9 * MB);
    }
    for (path, name, count, size) in [
        ("Users/Anna/AppData/Local/NVIDIA/DXCache", "shaders.nvph", 40, 90 * MB),
        ("Users/Anna/AppData/Local/D3DSCache/4f1c", "cache.idx", 6, 60 * MB),
        ("Users/Anna/AppData/Local/CrashDumps", "OrbitFreight.exe.dmp", 3, 640 * MB),
        ("Users/Anna/AppData/Local/npm-cache/_cacache/content-v2", "sha512", 300, 14 * MB),
        ("Users/Anna/.nuget/packages/runtime", "package.nupkg", 60, 40 * MB),
        ("Users/Anna/Projects/engine/target/debug", "engine.pdb", 120, 80 * MB),
        ("Users/Anna/AppData/Roaming/Apple Computer/MobileSync/Backup/00008110", "backup.db", 400, 90 * MB),
        ("Windows.old/Windows/System32", "library.dll", 900, 30 * MB),
        ("Windows/SoftwareDistribution/Download", "update.cab", 12, 300 * MB),
        ("Windows/LiveKernelReports", "WATCHDOG.dmp", 2, 900 * MB),
    ] {
        let at = d.path(root, path);
        for i in 0..count {
            let size = d.size(size / 8, size * 2);
            d.file(at, &format!("{i:03} {name}"), size);
        }
    }
    let engine = d.path(root, "Users/Anna/Projects/engine");
    d.file(engine, "Cargo.toml", 900);
    for project in projects {
        let at = d.path(root, &format!("Users/Anna/Projects/{project}"));
        d.file(at, "package.json", 900);
        d.file(at, "package-lock.json", 300 * KB);
    }

    let data = d.dir(root, "ProgramData");
    d.scatter(data, n / 60, &["store", "log", "cache"], &["dat", "log", "db", "cab"], 4 * KB, 9 * MB);
    let bin = d.dir(root, "$Recycle.Bin");
    d.scatter(bin, 30, &["$R"], &["zip", "mp4", "docx"], MB, 2 * GB);
    d.file(root, "pagefile.sys", 24 * GB);
    d.file(root, "hiberfil.sys", 13 * GB);
    d.batch
}
