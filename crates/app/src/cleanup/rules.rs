//! What is probably safe to remove, and where it is.
//!
//! Only what is known by its place or by what is in it is listed. If in doubt,
//! something is left out: a cache too few does no harm.

use crate::disk::Disk;
use crate::kinds::Kind;
use fx_index::{NONE, Tree};
use std::collections::HashMap;
use std::sync::LazyLock;

/// Smaller things are not worth the attention.
pub const LEAST: u64 = 1 << 20;
const DAY: u64 = 864_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    /// It comes back by itself.
    Safe,
    /// It comes back if the user does something.
    Again,
    /// It does not come back.
    Look,
    /// This app cannot remove it.
    Windows,
}

/// In the order in which they are shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Group {
    Temporary,
    Caches,
    Graphics,
    Crashes,
    Tools,
    Packages,
    Built,
    Installers,
    Backups,
    Upgrade,
    Updates,
    Reports,
    Bin,
}

impl Level {
    pub fn title(self) -> &'static str {
        match self {
            Level::Safe => "Safe to remove",
            Level::Again => "You can get these back",
            Level::Look => "Only you can tell",
            Level::Windows => "Windows has to remove these",
        }
    }

    pub fn about(self) -> &'static str {
        match self {
            Level::Safe => "Programs do without them, or make them again.",
            Level::Again => "But that takes a command or a download.",
            Level::Look => "Look at these before you remove them.",
            Level::Windows => "In its settings, under Storage and Temporary files.",
        }
    }
}

impl Group {
    pub fn level(self) -> Level {
        match self {
            Group::Temporary | Group::Caches | Group::Graphics | Group::Crashes => Level::Safe,
            Group::Tools | Group::Packages | Group::Built => Level::Again,
            Group::Installers | Group::Backups => Level::Look,
            Group::Upgrade | Group::Updates | Group::Reports | Group::Bin => Level::Windows,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Group::Temporary => "Temporary files",
            Group::Caches => "Caches of browsers and apps",
            Group::Graphics => "Graphics caches",
            Group::Crashes => "Crash reports",
            Group::Tools => "Downloads of developer tools",
            Group::Packages => "Packages in projects",
            Group::Built => "Build output",
            Group::Installers => "Old installers and disk images",
            Group::Backups => "Backups of iPhones and iPads",
            Group::Upgrade => "The version of Windows before this one",
            Group::Updates => "Files of Windows Update",
            Group::Reports => "Temporary files and crash reports of Windows",
            Group::Bin => "Recycle Bin",
        }
    }

    /// What it is, and what happens without it.
    pub fn about(self) -> &'static str {
        match self {
            Group::Temporary => {
                "Left behind by programs and installers. Only what has not changed for a week is listed."
            }
            Group::Caches => {
                "Pages, pictures and code, kept to show them faster the next time. Close the program first."
            }
            Group::Graphics => {
                "What games and the graphics driver prepared for your graphics card. Until it is made again, \
                 games may take longer to start or stutter."
            }
            Group::Crashes => {
                "What was in the memory of a program when it crashed. It only helps to find out why."
            }
            Group::Tools => {
                "What npm, pip, Cargo, NuGet and others keep after downloading it. They download it again when \
                 a project needs it."
            }
            Group::Packages => {
                "The install command of the project brings them back. The date is when the project last changed."
            }
            Group::Built => {
                "The next build makes it again. Check first whether a program you built keeps its own files \
                 there. The date is when the project last changed."
            }
            Group::Installers => {
                "In your downloads, and not changed for 30 days. Most can be downloaded again."
            }
            Group::Backups => {
                "Keep them, unless you have a newer backup or will never need to restore the device."
            }
            Group::Upgrade => {
                "Lets you go back after an upgrade. Windows removes it by itself after ten days."
            }
            Group::Updates => "Downloaded updates. Windows downloads them again if it still needs them.",
            Group::Reports => "Only of use to find out why something went wrong.",
            Group::Bin => "What you have deleted. It takes up space until the Recycle Bin is emptied.",
        }
    }
}

/// One file or folder that could go.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Found {
    pub node: u32,
    pub group: Group,
    /// When it last changed, or the project that it belongs to. As a FILETIME.
    pub changed: u64,
}

/// What a folder is, as far as that matters here.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Area {
    /// Where people have their projects.
    Open,
    /// Where apps keep their files for each user.
    Apps,
    /// Programs and Windows itself. What is in there belongs together.
    Closed,
}

/// `~` is the folder of a user, `*` any name. Upper and lower case do not matter.
const PLACES: &[(&str, Group)] = &[
    (r"~\AppData\Local\Temp\*", Group::Temporary),
    // Browsers and apps built like Chrome are recognised by what is in the folder.
    (r"~\AppData\Local\Mozilla\Firefox\Profiles\*\cache2", Group::Caches),
    (r"~\AppData\Local\Mozilla\Firefox\Profiles\*\startupCache", Group::Caches),
    (r"~\AppData\Local\Adobe\Common\Media Cache Files", Group::Caches),
    (r"~\AppData\Local\Adobe\Common\Media Cache", Group::Caches),
    (r"~\AppData\Roaming\Adobe\Common\Media Cache Files", Group::Caches),
    (r"~\AppData\Roaming\Adobe\Common\Media Cache", Group::Caches),
    (r"~\AppData\Local\JetBrains\*\caches", Group::Caches),
    (r"~\AppData\Local\JetBrains\*\index", Group::Caches),
    // What is in the folder, as one file in use would keep all of it there.
    (r"~\AppData\Local\D3DSCache\*", Group::Graphics),
    (r"~\AppData\Local\NVIDIA\DXCache\*", Group::Graphics),
    (r"~\AppData\Local\NVIDIA\GLCache\*", Group::Graphics),
    (r"~\AppData\LocalLow\NVIDIA\DXCache\*", Group::Graphics),
    (r"~\AppData\LocalLow\NVIDIA\PerDriverVersion\DXCache\*", Group::Graphics),
    (r"~\AppData\LocalLow\NVIDIA\PerDriverVersion\GLCache\*", Group::Graphics),
    (r"~\AppData\Local\AMD\DxCache\*", Group::Graphics),
    (r"~\AppData\Local\AMD\DxcCache\*", Group::Graphics),
    (r"~\AppData\Local\AMD\Dx9Cache\*", Group::Graphics),
    (r"~\AppData\Local\AMD\GLCache\*", Group::Graphics),
    (r"~\AppData\Local\AMD\VkCache\*", Group::Graphics),
    (r"~\AppData\LocalLow\Intel\ShaderCache\*", Group::Graphics),
    (r"~\AppData\Local\CrashDumps\*", Group::Crashes),
    (r"~\AppData\Local\npm-cache", Group::Tools),
    (r"~\AppData\Roaming\npm-cache", Group::Tools),
    (r"~\AppData\Local\Yarn\Cache", Group::Tools),
    (r"~\AppData\Local\Yarn\Berry\cache", Group::Tools),
    (r"~\AppData\Local\pnpm-cache", Group::Tools),
    (r"~\AppData\Local\pip\cache", Group::Tools),
    (r"~\AppData\Local\uv\cache", Group::Tools),
    (r"~\AppData\Local\pypoetry\Cache", Group::Tools),
    (r"~\AppData\Local\NuGet\v3-cache", Group::Tools),
    (r"~\AppData\Local\go-build", Group::Tools),
    (r"~\AppData\Local\Composer", Group::Tools),
    (r"~\AppData\Local\ms-playwright", Group::Tools),
    (r"~\AppData\Local\Cypress\Cache", Group::Tools),
    (r"~\AppData\Local\electron\Cache", Group::Tools),
    (r"~\AppData\Local\electron-builder\Cache", Group::Tools),
    (r"~\AppData\Local\node-gyp\Cache", Group::Tools),
    (r"~\AppData\Local\vcpkg\archives", Group::Tools),
    (r"~\AppData\Local\ccache", Group::Tools),
    (r"~\AppData\Local\Mozilla\sccache", Group::Tools),
    (r"~\AppData\Local\UnrealEngine\Common\DerivedDataCache", Group::Tools),
    (r"~\AppData\Local\Unity\cache", Group::Tools),
    (r"~\.nuget\packages", Group::Tools),
    (r"~\.gradle\caches", Group::Tools),
    (r"~\.m2\repository", Group::Tools),
    (r"~\.cargo\registry", Group::Tools),
    (r"~\.cargo\git", Group::Tools),
    (r"~\.bun\install\cache", Group::Tools),
    (r"~\go\pkg\mod", Group::Tools),
    (r"~\.cache\huggingface\hub", Group::Tools),
    (r"~\.cache\puppeteer", Group::Tools),
    (r"~\.cache\torch", Group::Tools),
    (r"~\Downloads\*", Group::Installers),
    (r"Downloads\*", Group::Installers),
    (r"~\Apple\MobileSync\Backup\*", Group::Backups),
    (r"~\AppData\Roaming\Apple Computer\MobileSync\Backup\*", Group::Backups),
    (r"Windows.old", Group::Upgrade),
    (r"$WINDOWS.~BT", Group::Upgrade),
    (r"$Windows.~WS", Group::Upgrade),
    (r"Windows\SoftwareDistribution\Download", Group::Updates),
    (r"Windows\SoftwareDistribution\DeliveryOptimization", Group::Updates),
    (
        r"Windows\ServiceProfiles\NetworkService\AppData\Local\Microsoft\Windows\DeliveryOptimization\Cache",
        Group::Updates,
    ),
    (r"Windows\Temp", Group::Reports),
    (r"Windows\MEMORY.DMP", Group::Reports),
    (r"Windows\Minidump", Group::Reports),
    (r"Windows\LiveKernelReports", Group::Reports),
    (r"ProgramData\Microsoft\Windows\WER", Group::Reports),
    (r"$Recycle.Bin", Group::Bin),
];

const AREAS: &[(&str, Area)] = &[
    (r"~\AppData", Area::Apps),
    ("Windows", Area::Closed),
    ("Program Files", Area::Closed),
    ("Program Files (x86)", Area::Closed),
    ("ProgramData", Area::Closed),
    ("System Volume Information", Area::Closed),
];

/// All places at once, as a tree of names.
#[derive(Default)]
struct Step {
    next: Vec<(&'static str, u32)>,
    /// Where any other name leads.
    any: Option<u32>,
    group: Option<Group>,
    area: Option<Area>,
    is_home: bool,
}

static STEPS: LazyLock<Vec<Step>> = LazyLock::new(|| {
    let mut steps = vec![Step::default()];
    let mut to = |path: &'static str| {
        let mut at = 0;
        for name in path.split('\\').flat_map(|n| if n == "~" { ["Users", "*"] } else { [n, ""] }) {
            let known = match name {
                "" => continue,
                "*" => steps[at].any,
                _ => steps[at].next.iter().find(|(n, _)| *n == name).map(|n| n.1),
            };
            let next = known.unwrap_or(steps.len() as u32);
            if known.is_none() {
                steps.push(Step::default());
                match name {
                    "*" => steps[at].any = Some(next),
                    _ => steps[at].next.push((name, next)),
                }
            }
            at = next as usize;
        }
        at
    };
    let groups: Vec<_> = PLACES.iter().map(|(path, group)| (to(path), *group)).collect();
    let areas: Vec<_> = AREAS.iter().map(|(path, area)| (to(path), *area)).collect();
    let home = to("~");
    groups.into_iter().for_each(|(at, group)| steps[at].group = Some(group));
    areas.into_iter().for_each(|(at, area)| steps[at].area = Some(area));
    steps[home].is_home = true;
    steps
});

/// Where the search is, in one folder.
#[derive(Debug, Clone, Copy)]
struct At {
    /// In [`STEPS`], or [`NONE`] if no place is further inside.
    step: u32,
    area: Area,
    /// In a folder that Git looks after.
    in_git: bool,
    /// The folder says which Python packages it needs.
    needs_python: bool,
    /// It is a part of something that was found, or not there.
    done: bool,
}

impl At {
    const DRIVE: At = At { step: 0, area: Area::Open, in_git: false, needs_python: false, done: false };

    fn enter(self, above: &[u8], name: &[u8], own: Option<&str>) -> Self {
        let is = |a: &[u8], b: &str| a.eq_ignore_ascii_case(b.as_bytes());
        let here = STEPS.get(self.step as usize);
        let step = here.map_or(NONE, |s| step(s, name));
        let there = STEPS.get(step as usize);
        let mut area = there.and_then(|s| s.area).unwrap_or(self.area);
        // What belongs to somebody else is not this user's to remove.
        if there.is_some_and(|s| s.is_home) && own.is_some_and(|own| !is(name, own)) {
            return Self { step: NONE, area: Area::Closed, ..self };
        }
        // Editors and other tools have what they need in folders like these,
        // which look like projects, but are not.
        if here.is_some_and(|s| s.is_home) && name.starts_with(b".")
            || is(name, "app") && is(above, "resources")
            || is(name, "node_modules")
            || matches!(Kind::of_place(name, false), Some(Kind::Game))
        {
            area = Area::Closed;
        }
        Self { step, area, ..self }
    }
}

fn step(here: &Step, name: &[u8]) -> u32 {
    let known = here.next.iter().find(|(n, _)| n.as_bytes().eq_ignore_ascii_case(name));
    known.map(|n| n.1).or(here.any).unwrap_or(NONE)
}

/// What a folder has in it that tells what it is.
#[derive(Default)]
struct Signs {
    package_json: bool,
    lock: bool,
    git: bool,
    cargo: bool,
    maven: bool,
    gradle: bool,
    dotnet: bool,
    unreal: bool,
    assets: bool,
    settings: bool,
    cmake_cache: bool,
    cmake_files: bool,
    cmake_lists: bool,
    python: bool,
    python_needs: bool,
}

impl Signs {
    fn of(tree: &Tree, folder: u32) -> Self {
        let mut s = Self::default();
        for c in tree.children(folder).filter(|&c| !tree.is_gone(c)) {
            let name = tree.name(c);
            let ends = |end: &str| {
                name.len() > end.len() && name[name.len() - end.len()..].eq_ignore_ascii_case(end.as_bytes())
            };
            if tree.is_dir(c) {
                match name {
                    b".git" => s.git = true,
                    b"Assets" => s.assets = true,
                    b"ProjectSettings" => s.settings = true,
                    b"CMakeFiles" => s.cmake_files = true,
                    _ => {}
                }
                continue;
            }
            match name {
                b"package.json" => s.package_json = true,
                b"package-lock.json" | b"yarn.lock" | b"pnpm-lock.yaml" | b"bun.lock" | b"bun.lockb" => {
                    s.lock = true;
                }
                // Another working folder of the same repository.
                b".git" => s.git = true,
                b"Cargo.toml" => s.cargo = true,
                b"pom.xml" => s.maven = true,
                b"build.gradle" | b"build.gradle.kts" | b"settings.gradle" | b"settings.gradle.kts" => {
                    s.gradle = true;
                }
                b"CMakeCache.txt" => s.cmake_cache = true,
                b"CMakeLists.txt" => s.cmake_lists = true,
                b"pyvenv.cfg" => s.python = true,
                b"pyproject.toml" | b"setup.py" | b"setup.cfg" | b"Pipfile" | b"uv.lock" | b"poetry.lock" => {
                    s.python_needs = true;
                }
                // There can be more than one, such as `requirements-dev.txt`.
                _ if name.starts_with(b"requirements") && ends(".txt") => s.python_needs = true,
                _ if ends(".csproj") || ends(".fsproj") || ends(".vbproj") => s.dotnet = true,
                _ if ends(".uproject") => s.unreal = true,
                _ => {}
            }
        }
        s
    }

    /// What the folder is itself. `needs_python`: whether the one around it says
    /// which packages belong in there. If nothing does, nobody can bring them
    /// back, and it may be a program that was installed that way.
    fn itself(&self, needs_python: bool) -> Option<Group> {
        // Otherwise the source code is in the same folder.
        let made = self.cmake_cache && self.cmake_files && !self.cmake_lists;
        if self.python { needs_python.then_some(Group::Packages) } else { made.then_some(Group::Built) }
    }

    /// What a folder in there is.
    fn inside(&self, name: &[u8], in_git: bool) -> Option<Group> {
        let is = |names: &[&str]| names.iter().any(|n| name.eq_ignore_ascii_case(n.as_bytes()));
        // Programs come with this folder as well, but not with these files.
        if self.package_json && is(&["node_modules"]) && (self.lock || in_git) {
            return Some(Group::Packages);
        }
        let built = self.package_json
            && is(&[".next", ".nuxt", ".svelte-kit", ".angular", ".parcel-cache", ".turbo"])
            || (self.cargo || self.maven) && is(&["target"])
            || self.gradle && is(&["build", ".gradle"])
            || self.dotnet && is(&["bin", "obj"])
            || self.unreal && is(&["Intermediate", "DerivedDataCache"])
            || self.assets && self.settings && is(&["Library"]);
        built.then_some(Group::Built)
    }
}

/// Whether it is a cache of a browser, or of an app that is built like one.
/// The names alone could be anything.
fn is_web_cache(tree: &Tree, folder: u32) -> bool {
    let name = tree.name(folder);
    let is = |names: &[&str]| names.iter().any(|n| name.eq_ignore_ascii_case(n.as_bytes()));
    let signs: &[&[u8]] = if is(&["Cache"]) {
        &[b"Cache_Data"]
    } else if is(&["Code Cache"]) {
        &[b"js", b"wasm"]
    } else if is(&["GPUCache", "ShaderCache", "GrShaderCache", "DawnCache", "DawnGraphiteCache"])
        || is(&["DawnWebGPUCache", "GraphiteDawnCache"])
    {
        &[b"data_0"]
    } else {
        return false;
    };
    tree.children(folder).any(|c| signs.contains(&tree.name(c)))
}

fn is_installer(name: &[u8]) -> bool {
    let Some(dot) = name.iter().rposition(|&b| b == b'.') else { return false };
    let is = |e: &&str| name[dot + 1..].eq_ignore_ascii_case(e.as_bytes());
    ["exe", "msi", "msix", "msixbundle", "appx", "appxbundle", "iso", "img"].iter().any(is)
}

/// Everything on a drive that could go, each kind with the largest first. `own`
/// is the name of the folder of this user, if it is on this drive.
pub fn find(disk: &Disk, own: Option<&str>) -> Vec<Found> {
    let tree = &*disk.tree;
    let mut all: HashMap<u32, Group> = HashMap::new();
    let mut at = vec![At { done: true, ..At::DRIVE }; disk.slots()];
    for (slot, folder) in disk.folders() {
        let up = tree.parent[folder as usize];
        let mut here = if folder == tree.root {
            // It may be a folder that was scanned by itself.
            let names: Vec<&str> = disk.label.split(['\\', '/']).filter(|n| !n.is_empty()).collect();
            let mut here = At::DRIVE;
            let mut above = "";
            for name in names.iter().skip(1) {
                here = here.enter(above.as_bytes(), name.as_bytes(), own);
                above = name;
            }
            here
        } else {
            let Some(above) = disk.slot(up).map(|s| at[s]) else { continue };
            if above.done || all.contains_key(&folder) || tree.is_gone(folder) {
                continue;
            }
            above.enter(tree.name(up), tree.name(folder), own)
        };
        if let Some(known) = STEPS.get(here.step as usize) {
            for c in tree.children(folder) {
                let group = STEPS.get(step(known, tree.name(c)) as usize).and_then(|s| s.group);
                // Folders in the downloads can be anything, also projects.
                let counts =
                    |g: &Group| *g != Group::Installers || !tree.is_dir(c) && is_installer(tree.name(c));
                all.extend(group.filter(counts).map(|g| (c, g)));
            }
        }
        match here.area {
            Area::Closed => {
                if tree.name(folder).eq_ignore_ascii_case(b"steamapps") {
                    let shaders = |&c: &u32| tree.name(c).eq_ignore_ascii_case(b"shadercache");
                    all.extend(tree.children(folder).find(shaders).map(|c| (c, Group::Graphics)));
                }
            }
            Area::Apps => {
                let caches = tree.children(folder).filter(|&c| tree.is_dir(c) && is_web_cache(tree, c));
                all.extend(caches.map(|c| (c, Group::Caches)));
            }
            Area::Open => {
                let signs = Signs::of(tree, folder);
                here.in_git |= signs.git;
                if let Some(group) = signs.itself(here.needs_python).filter(|_| folder != tree.root) {
                    all.insert(folder, group);
                    continue;
                }
                here.needs_python = signs.python_needs;
                for c in tree.children(folder).filter(|&c| tree.is_dir(c)) {
                    if let Some(group) = signs.inside(tree.name(c), here.in_git) {
                        all.insert(c, group);
                    }
                }
            }
        }
        at[slot] = here;
    }

    let changed = last_changes(disk, &all);
    let mut found: Vec<Found> = all
        .into_iter()
        .filter(|&(n, _)| tree.allocated[n as usize] >= LEAST && !tree.is_gone(n) && !tree.is_group(n))
        .filter_map(|(node, group)| {
            let of = |n: u32| disk.slot(n).map_or(tree.modified[n as usize], |s| changed[s]);
            let with_project = matches!(group, Group::Packages | Group::Built);
            let changed = Some(of(if with_project { tree.parent[node as usize] } else { node }));
            let changed = changed.filter(|&t| t > 0).unwrap_or(tree.modified[node as usize]);
            let days = disk.now().saturating_sub(changed) / DAY;
            let counts = match group {
                Group::Temporary => days >= 7,
                Group::Installers => days >= 30,
                _ => true,
            };
            counts.then_some(Found { node, group, changed })
        })
        .collect();
    found.sort_by_key(|f| (f.group, std::cmp::Reverse(tree.allocated[f.node as usize]), f.node));
    found
}

/// For each folder, by its slot, when a file in there last changed. What was
/// found does not count for the folders around it.
fn last_changes(disk: &Disk, found: &HashMap<u32, Group>) -> Vec<u64> {
    let tree = &*disk.tree;
    let mut last = vec![0; disk.slots()];
    for n in 0..tree.len() as u32 {
        if disk.is_there(n)
            && !disk.is_folder(n)
            && !tree.is_gone(n)
            && let Some(slot) = disk.slot(tree.parent[n as usize])
        {
            last[slot] = last[slot].max(tree.modified[n as usize]);
        }
    }
    let folders: Vec<_> = disk.folders().collect();
    for (slot, folder) in folders.into_iter().rev() {
        if folder != tree.root
            && !found.contains_key(&folder)
            && let Some(up) = disk.slot(tree.parent[folder as usize])
        {
            last[up] = last[up].max(last[slot]);
        }
    }
    last
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synthetic::{self, NOW};
    use fx_ntfs::{Batch, FileEntry, Link, ROOT_RECORD};

    /// A drive with these files, each 2 MB. A number of days at the end says how
    /// long ago it changed.
    fn drive(label: &str, paths: &[&str]) -> Disk {
        let mut batch = Batch::default();
        let mut known: HashMap<String, u32> = HashMap::from([(String::new(), ROOT_RECORD)]);
        let mut add = |parent: u32, name: &str, days: Option<u64>, record: u32| {
            batch.files.push(FileEntry {
                record,
                sequence: 1,
                is_dir: days.is_none(),
                attributes: if days.is_none() { 0x1000_0000 } else { 0x20 },
                modified: NOW - days.unwrap_or(0) * DAY,
                size: if days.is_some() { 2 * LEAST } else { 0 },
                allocated: if days.is_some() { 2 * LEAST } else { 0 },
            });
            batch.links.push(Link {
                record,
                parent,
                parent_sequence: 1,
                name_len: name.len() as u16,
                name_offset: batch.names.len() as u32,
            });
            batch.names.extend_from_slice(name.as_bytes());
        };
        add(ROOT_RECORD, ".", None, ROOT_RECORD);
        let mut next = 24;
        for path in paths {
            let (path, days) = path.rsplit_once('|').map_or((*path, 0), |(p, d)| (p, d.parse().unwrap()));
            let mut at = String::new();
            let names: Vec<_> = path.split('\\').collect();
            for (i, name) in names.iter().enumerate() {
                let parent = known[&at];
                at = format!("{at}\\{name}");
                known.entry(at.clone()).or_insert_with(|| {
                    add(parent, name, (i + 1 == names.len()).then_some(days), next);
                    next += 1;
                    next - 1
                });
            }
        }
        Disk::new(label.into(), Tree::build(vec![batch]), NOW)
    }

    fn found(label: &str, paths: &[&str], own: Option<&str>) -> Vec<(Group, String, u64)> {
        let disk = drive(label, paths);
        let mut all: Vec<_> = find(&disk, own)
            .into_iter()
            .map(|f| (f.group, disk.path(f.node), (NOW - f.changed) / DAY))
            .collect();
        all.sort();
        all
    }

    fn names(all: &[(Group, String, u64)]) -> Vec<&str> {
        all.iter().map(|f| &*f.1).collect()
    }

    #[test]
    fn places_that_programs_fill() {
        let all = found(
            "C:",
            &[
                r"Users\Anna\AppData\Local\Temp\old\a.tmp|9",
                r"Users\Anna\AppData\Local\Temp\used\a.tmp|9",
                r"Users\Anna\AppData\Local\Temp\used\deep\b.tmp|2",
                r"Users\Anna\AppData\Local\Temp\c.tmp|7",
                r"Users\Anna\AppData\Local\Temp\d.tmp|6",
                r"Users\Anna\AppData\Local\Some\Browser\User Data\Default\Cache\Cache_Data\f_1",
                r"Users\Anna\AppData\Local\Some\Browser\User Data\Default\Code Cache\js\a",
                r"Users\Anna\AppData\Local\Some\Browser\User Data\Default\Cache notes\a",
                r"Users\Anna\AppData\Roaming\chat\GPUCache\data_0",
                r"Users\Anna\AppData\Roaming\music\Cache\my songs\a.mp3",
                r"Users\Anna\AppData\Local\mozilla\firefox\profiles\x.default\cache2\entries\A",
                r"Users\Anna\AppData\Local\CrashDumps\game.exe.1.dmp",
                r"Users\Anna\AppData\Local\NVIDIA\DXCache\1.nvph",
                r"Users\Anna\AppData\Local\npm-cache\_cacache\a",
                r"Users\Anna\.cargo\registry\src\a",
                r"Users\Anna\.cargo\bin\cargo.exe",
                r"Users\Berta\AppData\Local\CrashDumps\game.exe.1.dmp",
                r"Users\Anna\Pictures\Cache\Cache_Data\holiday.jpg",
                r"Games\steamapps\shadercache\1\a",
                r"Games\steamapps\common\Game\data.pak",
                r"$Recycle.Bin\S-1-5-21\$R1.mp4",
                r"Windows\SoftwareDistribution\Download\a.cab",
                r"Windows\MEMORY.DMP",
                r"Windows\System32\a.dll",
                r"Windows.old\Users\Anna\AppData\Local\CrashDumps\a.dmp",
            ],
            Some("anna"),
        );
        assert_eq!(
            names(&all),
            [
                r"C:\Users\Anna\AppData\Local\Temp\c.tmp",
                r"C:\Users\Anna\AppData\Local\Temp\old",
                r"C:\Users\Anna\AppData\Local\Some\Browser\User Data\Default\Cache",
                r"C:\Users\Anna\AppData\Local\Some\Browser\User Data\Default\Code Cache",
                r"C:\Users\Anna\AppData\Local\mozilla\firefox\profiles\x.default\cache2",
                r"C:\Users\Anna\AppData\Roaming\chat\GPUCache",
                r"C:\Games\steamapps\shadercache",
                r"C:\Users\Anna\AppData\Local\NVIDIA\DXCache\1.nvph",
                r"C:\Users\Anna\AppData\Local\CrashDumps\game.exe.1.dmp",
                r"C:\Users\Anna\.cargo\registry",
                r"C:\Users\Anna\AppData\Local\npm-cache",
                r"C:\Windows.old",
                r"C:\Windows\SoftwareDistribution\Download",
                r"C:\Windows\MEMORY.DMP",
                r"C:\$Recycle.Bin",
            ]
        );
    }

    #[test]
    fn projects_and_not_what_only_looks_like_one() {
        let all = found(
            "D:",
            &[
                r"code\shop\package.json|400",
                r"code\shop\package-lock.json|500",
                r"code\shop\node_modules\a\node_modules\b\index.js|3",
                r"code\shop\node_modules\a\package.json|3",
                r"code\shop\.next\cache\a|3",
                r"code\many\.git\HEAD|20",
                r"code\many\packages\one\package.json|90",
                r"code\many\packages\one\node_modules\a\index.js",
                r"code\engine\Cargo.toml|60",
                r"code\engine\src\main.rs|50",
                r"code\engine\target\debug\engine.exe|1",
                r"code\plans\target\year.docx",
                r"code\tool\tool.csproj|10",
                r"code\tool\obj\a.dll",
                r"code\tool\bin\Debug\tool.exe",
                r"code\native\CMakeLists.txt",
                r"code\native\out\CMakeCache.txt",
                r"code\native\out\CMakeFiles\a.obj",
                r"code\here\CMakeLists.txt",
                r"code\here\CMakeCache.txt",
                r"code\here\CMakeFiles\a.obj",
                r"code\learn\notes.py|30",
                r"code\learn\requirements-dev.txt|40",
                r"code\learn\venv\pyvenv.cfg",
                r"code\learn\venv\Lib\site-packages\a.py",
                // Nothing says what is in there, so it could not be made again.
                r"code\try\notes.py|30",
                r"code\try\venv\pyvenv.cfg",
                r"code\try\venv\Lib\site-packages\a.py",
                r"Users\Anna\pipx\venvs\tool\pyvenv.cfg",
                r"Users\Anna\pipx\venvs\tool\Lib\site-packages\a.py",
                r"code\world\Assets\hero.fbx|5",
                r"code\world\ProjectSettings\ProjectVersion.txt|70",
                r"code\world\Library\a",
                r"books\Library\a.pdf",
                // These are programs.
                r"Apps\Chat\resources\app\package.json",
                r"Apps\Chat\resources\app\package-lock.json",
                r"Apps\Chat\resources\app\node_modules\a\index.js",
                r"Apps\Tool\package.json",
                r"Apps\Tool\node_modules\a\index.js",
                r"steamapps\common\Game\package.json",
                r"steamapps\common\Game\package-lock.json",
                r"steamapps\common\Game\node_modules\a\index.js",
                r"Program Files\node\package.json",
                r"Program Files\node\yarn.lock",
                r"Program Files\node\node_modules\npm\index.js",
                r"Users\Anna\.vscode\extensions\one\package.json",
                r"Users\Anna\.vscode\extensions\one\yarn.lock",
                r"Users\Anna\.vscode\extensions\one\node_modules\a\index.js",
            ],
            None,
        );
        assert_eq!(
            all.iter().map(|(g, p, d)| (*g, &**p, *d)).collect::<Vec<_>>(),
            [
                (Group::Packages, r"D:\code\learn\venv", 30),
                (Group::Packages, r"D:\code\many\packages\one\node_modules", 90),
                (Group::Packages, r"D:\code\shop\node_modules", 400),
                (Group::Built, r"D:\code\engine\target", 50),
                (Group::Built, r"D:\code\native\out", 0),
                (Group::Built, r"D:\code\shop\.next", 400),
                (Group::Built, r"D:\code\tool\bin", 10),
                (Group::Built, r"D:\code\tool\obj", 10),
                (Group::Built, r"D:\code\world\Library", 5),
            ]
        );
    }

    #[test]
    fn a_folder_that_was_scanned_by_itself_is_at_its_place() {
        let files = [r"Temp\old.tmp|30", r"npm-cache\a", r"setup.exe|40", r"shop\node_modules\a.js"];
        let all = found(r"C:\Users\Anna\AppData\Local", &files, Some("Anna"));
        assert_eq!(
            names(&all),
            [r"C:\Users\Anna\AppData\Local\Temp\old.tmp", r"C:\Users\Anna\AppData\Local\npm-cache"]
        );
        let all = found(r"C:\Users\Anna\Downloads", &files, Some("Anna"));
        assert_eq!(names(&all), [r"C:\Users\Anna\Downloads\setup.exe"]);
        assert_eq!(found(r"C:\Users\Berta\Downloads", &files, Some("Anna")), []);
        assert_eq!(found(r"\\server\share\Downloads", &files, None), []);
    }

    #[test]
    fn old_installers() {
        let all = found(
            "C:",
            &[
                r"Users\Anna\Downloads\setup.EXE|30",
                r"Users\Anna\Downloads\new.exe|29",
                r"Users\Anna\Downloads\letter.pdf|300",
                r"Users\Anna\Downloads\portable\tool.exe|300",
                r"Users\Anna\Downloads\archive.zip|300",
                r"Users\Anna\Downloads\code\Cargo.toml|300",
                r"Users\Anna\Downloads\code\target\a.exe|300",
                r"Users\Anna\Desktop\game.exe|300",
                r"Downloads\linux.iso|300",
            ],
            None,
        );
        assert_eq!(
            names(&all),
            [
                r"C:\Users\Anna\Downloads\code\target",
                r"C:\Downloads\linux.iso",
                r"C:\Users\Anna\Downloads\setup.EXE",
            ]
        );
    }

    #[test]
    fn the_app_may_remove_what_it_offers_to() {
        use fx_shell::protect::{Known, reason};
        let disk = synthetic::disk(20_000);
        let all = find(&disk, None);
        let mut groups: Vec<Group> = all.iter().map(|f| f.group).collect();
        groups.dedup();
        assert_eq!(groups.len(), 13, "{groups:?}");
        for f in all.iter().filter(|f| f.group.level() != Level::Windows) {
            let path = disk.wide_path(f.node).unwrap();
            assert_eq!(reason(&path, &Known::usual("Anna")), None, "{}", disk.path(f.node));
        }
        // None of them is inside another one.
        for f in &all {
            let around = disk.ancestors(f.node);
            assert!(all.iter().all(|o| o.node == f.node || !around.contains(&o.node)));
        }
    }

    #[test]
    #[ignore = "measures"]
    fn time_to_find() {
        let disk = synthetic::disk(3_000_000);
        let started = std::time::Instant::now();
        let all = find(&disk, None);
        println!("{} in {:?}", all.len(), started.elapsed());
    }
}
