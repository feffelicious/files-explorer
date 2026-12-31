//! A made-up startup disk of a Mac, for pictures and for trying out the design.

use crate::disk::Disk;
use crate::synthetic::{GB, KB, MB, Maker, NOW};
use fx_index::Tree;

/// About `target` files and folders, roughly 800 GB.
pub fn disk(target: u32) -> Disk {
    let mut disk = Disk::new("Macintosh HD".into(), Tree::build(vec![make(target)]), NOW);
    let used = disk.bytes(disk.tree.root) + 34 * GB;
    disk.place = Some("/".into());
    disk.capacity = Some((994_000_000_000.max(used), used));
    disk
}

fn make(target: u32) -> fx_ntfs::Batch {
    let (mut d, root) = Maker::new();
    let n = u64::from(target);
    let code = &["index", "utils", "core", "parser", "types", "client", "helpers", "schema", "main", "state"];
    let parts = &["shell", "net", "crypt", "ui", "media", "kernel", "print", "input", "store", "driver"];

    let system = d.path(root, "System/Library");
    for (name, share) in [("PrivateFrameworks", 12), ("Frameworks", 25), ("Extensions", 50)] {
        let at = d.dir(system, name);
        d.scatter(at, n / share, parts, &["dylib", "car", "strings", "plist", "nib"], KB, 400 * KB);
    }
    let assets = d.dir(system, "AssetsV2");
    d.scatter(assets, 60, &["voice", "font", "model"], &["zip", "dat"], 10 * MB, 900 * MB);

    let programs = d.dir(root, "Applications");
    for (i, app) in
        ["Photo Studio", "Office Suite", "Browser", "Video Editor", "Code Editor", "3D Modeller", "Notes"]
            .iter()
            .enumerate()
    {
        let at = d.path(programs, &format!("{app}.app/Contents"));
        let count = n / (50 + 30 * i as u64);
        d.scatter(at, count, parts, &["dylib", "png", "json", "car", "dat"], 2 * KB, 3 * MB);
    }

    let user = d.path(root, "Users/Anna");
    let movies = d.dir(user, "Movies");
    for year in 2021..=2026 {
        let at = d.dir(movies, &format!("{year}"));
        let names = &["Holiday", "Birthday", "Skiing", "Garden", "Boat trip"];
        d.scatter(at, 34, names, &["mp4", "mov"], 60 * MB, 2 * GB);
    }
    let photos = d.path(user, "Pictures/Photos Library.photoslibrary/originals");
    d.scatter(photos, n / 60, &["IMG", "DSC", "Pano"], &["heic", "jpg", "mov"], MB, 24 * MB);
    let downloads = d.dir(user, "Downloads");
    let names = &["setup", "invoice", "archive", "manual"];
    d.scatter(downloads, 130, names, &["zip", "dmg", "pdf", "pkg"], 100 * KB, 6 * GB);
    let documents = d.dir(user, "Documents");
    let names = &["Report", "Budget", "Letter", "Plan"];
    d.scatter(documents, n / 250, names, &["pages", "numbers", "pdf", "key"], 20 * KB, 9 * MB);
    let music = d.path(user, "Music/Music");
    d.scatter(music, n / 1200, &["Track", "Live", "Demo"], &["flac", "mp3", "m4a"], 3 * MB, 45 * MB);

    let steam = d.path(user, "Library/Application Support/Steam/steamapps/common");
    for (game, gb) in [("Northern Rally", 58), ("Castle Keeper II", 31), ("Tiny Farm", 4)] {
        let at = d.dir(steam, game);
        for i in 0..8 {
            let size = gb * GB / 10 + d.below(GB / 2);
            d.file(at, &format!("chunk{i:02}.pak"), size);
        }
    }
    let backup = d.path(user, "Library/Application Support/MobileSync/Backup/00008110");
    d.scatter(backup, 400, &["a", "b", "c"], &["db", "dat"], 20 * MB, 200 * MB);
    let caches = d.path(user, "Library/Caches");
    d.scatter(caches, n / 14, &["f_", "data_", "index"], &["bin", "js", "webp", "tmp"], KB, 700 * KB);
    let containers = d.path(user, "Library/Containers");
    d.scatter(containers, n / 12, &["state", "cache", "entry"], &["db", "plist", "json"], 400, 900 * KB);
    let machines = d.path(user, "Virtual machines");
    d.file(machines, "Linux build server.img", 46 * GB);

    let repos = d.dir(user, "Projects");
    let left = n.saturating_sub(d.count() + 40);
    for project in ["web shop", "dashboard", "mobile app", "home automation"] {
        let at = d.dir(repos, project);
        let src = d.dir(at, "src");
        d.scatter(src, 400.min(left / 60), code, &["tsx", "css", "json", "md"], 500, 60 * KB);
        let modules = d.dir(at, "node_modules");
        let count = (left / 4).saturating_sub(420);
        d.scatter(modules, count, code, &["js", "js", "map", "json", "md", "tsx"], 300, 90 * KB);
    }
    let trash = d.dir(user, ".Trash");
    d.scatter(trash, 30, &["old"], &["zip", "mp4", "pages"], MB, 2 * GB);
    d.batch
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_looks_like_a_mac() {
        let disk = disk(20_000);
        let trash = disk.tree.folders_from_root().into_iter().find(|&n| disk.name(n) == ".Trash").unwrap();
        assert_eq!(disk.path(trash), "/Users/Anna/.Trash");
        assert!((15_000..=25_000).contains(&disk.tree.len()), "{}", disk.tree.len());
        let (capacity, used) = disk.capacity.unwrap();
        assert!(disk.bytes(disk.tree.root) < used && used < capacity);
    }
}
