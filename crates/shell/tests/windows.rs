//! What happens on a real Windows. Everything goes on in new folders, and what
//! ends up in the Recycle Bin is taken out again.
//!
//! The ignored ones change settings of the Recycle Bin or open windows. Each
//! has to run in a process of its own, as Windows looks at the settings once.

#![cfg(windows)]

use fx_shell::{Item, Refusal, is_elevated, recycle};
use std::fs::{self, File, OpenOptions};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().collect()
}

/// A new folder that is gone at the end.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        Self::on(&std::env::temp_dir())
    }

    fn on(place: &Path) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        // Without short names, which Windows would give back in full.
        let place = fs::canonicalize(place).unwrap();
        let place = place.to_str().unwrap().trim_start_matches(r"\\?\").to_owned();
        let name = format!("fx shell {} {}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let dir = Path::new(&place).join(name);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn file(&self, name: &str, bytes: usize) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, vec![b'a'; bytes]).unwrap();
        path
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(format!(r"\\?\{}", self.0.display()));
    }
}

fn item(path: &Path) -> Item {
    Item { path: wide(path), is_dir: path.is_dir(), record: None }
}

fn move_all(paths: &[&Path]) -> Vec<Result<(), Refusal>> {
    let results = recycle(&paths.iter().map(|p| item(p)).collect::<Vec<_>>());
    for (path, result) in paths.iter().zip(&results) {
        println!("{}: {result:?}", path.display());
    }
    results
}

/// What the Recycle Bin has from this place: its own files with the path, and the contents.
fn in_bin(path: &Path) -> Vec<(PathBuf, PathBuf)> {
    let text = wide(path).iter().flat_map(|u| u.to_le_bytes()).collect::<Vec<_>>();
    let bin = path.ancestors().last().unwrap().join("$Recycle.Bin");
    let folders = fs::read_dir(bin).unwrap().flatten().filter_map(|f| fs::read_dir(f.path()).ok());
    let notes = folders.flat_map(|f| f.flatten().map(|f| f.path()));
    let notes = notes.filter(|p| p.file_name().unwrap().to_str().is_some_and(|n| n.starts_with("$I")));
    let about = |note: &PathBuf| {
        fs::read(note).is_ok_and(|b| b.len() > 28 && b[28..].strip_suffix(&[0, 0]) == Some(&text[..]))
    };
    let pair = |note: PathBuf| {
        let name = note.file_name().unwrap().to_str().unwrap().replacen("$I", "$R", 1);
        (note.with_file_name(name), note)
    };
    notes.filter(about).map(pair).collect()
}

/// It has to be there once, with everything in it. Then it is not needed any more.
fn take_out(path: &Path) -> u64 {
    assert!(!path.exists(), "{} is still there", path.display());
    let found = in_bin(path);
    assert_eq!(found.len(), 1, "{} is not in the Recycle Bin", path.display());
    let (contents, note) = &found[0];
    let bytes = if contents.is_dir() {
        let all = fs::read_dir(contents).unwrap().flatten();
        all.map(|f| f.metadata().unwrap().len()).sum()
    } else {
        contents.metadata().unwrap().len()
    };
    if contents.is_dir() {
        fs::remove_dir_all(contents).unwrap();
    } else {
        let mut access = contents.metadata().unwrap().permissions();
        #[expect(clippy::permissions_set_readonly_false)]
        access.set_readonly(false);
        fs::set_permissions(contents, access).unwrap();
        fs::remove_file(contents).unwrap();
    }
    fs::remove_file(note).unwrap();
    bytes
}

fn stays(path: &Path) {
    assert!(path.exists(), "{} is gone", path.display());
    assert!(in_bin(path).is_empty());
}

#[test]
fn files_and_folders_go_to_the_recycle_bin() {
    let dir = Dir::new();
    let film = dir.file("Räksmörgås, 日本.mp4", 5000);
    let locked = dir.file("read only.txt", 10);
    let mut access = locked.metadata().unwrap().permissions();
    access.set_readonly(true);
    fs::set_permissions(&locked, access).unwrap();
    let folder = dir.0.join("folder");
    dir.file("folder/a", 100);
    dir.file("folder/b", 200);
    let results = move_all(&[&film, &locked, &folder]);
    assert!(results.iter().all(Result::is_ok), "{results:?}");
    assert_eq!([&film, &locked, &folder].map(|p| take_out(p)), [5000, 10, 300]);
}

#[test]
fn a_web_page_does_not_take_its_pictures_along() {
    let dir = Dir::new();
    let page = dir.file("page.htm", 10);
    let picture = dir.file("page_files/picture.png", 20);
    assert_eq!(move_all(&[&page]), [Ok(())]);
    take_out(&page);
    stays(&picture);
}

#[test]
fn what_is_in_use_stays_and_the_rest_goes() {
    let dir = Dir::new();
    let (before, open, after) = (dir.file("1.txt", 1), dir.file("2.txt", 2), dir.file("4.txt", 4));
    let inside = dir.file("3/open.txt", 3);
    let folder = dir.0.join("3");
    // Others may read them, but not delete them.
    let hold = |path: &Path| OpenOptions::new().read(true).share_mode(1).open(path).unwrap();
    let held = [hold(&open), hold(&inside)];
    let results = move_all(&[&before, &open, &folder, &after]);
    drop(held);
    assert_eq!(results, [Ok(()), Err(Refusal::InUse), Err(Refusal::InUse), Ok(())]);
    assert_eq!([&before, &after].map(|p| take_out(p)), [1, 4]);
    [&open, &folder, &inside].into_iter().for_each(|p| stays(p));
}

#[test]
fn something_else_with_the_same_path_stays() {
    let dir = Dir::new();
    let file = dir.file("a.txt", 1);
    let output = Command::new("fsutil").args(["file", "queryfileid"]).arg(&file).output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let id = text.rsplit("0x").next().and_then(|n| u128::from_str_radix(n, 16).ok()).expect(&text) as u64;
    let (record, sequence) = (id as u32, (id >> 48) as u16);
    let ask = |is_dir, record| recycle(&[Item { path: wide(&file), is_dir, record }]);
    assert_eq!(ask(false, Some((record, sequence.wrapping_add(1)))), [Err(Refusal::Different)]);
    assert_eq!(ask(false, Some((record + 1, sequence))), [Err(Refusal::Different)]);
    assert_eq!(ask(true, None), [Err(Refusal::Different)]);
    stays(&file);
    assert_eq!(ask(false, Some((record, sequence))), [Ok(())]);
    take_out(&file);
    assert_eq!(ask(false, None), [Err(Refusal::NotThere)]);
}

#[test]
fn names_that_mean_something_else_are_left_alone() {
    let dir = Dir::new();
    let other = dir.file("notes", 1);
    // Windows' functions take this one for the other.
    let odd = PathBuf::from(format!(r"\\?\{}\notes.", dir.0.display()));
    fs::write(&odd, "a").unwrap();
    let path = dir.0.join("notes.");
    assert_eq!(recycle(&[Item { path: wide(&path), is_dir: false, record: None }]), [Err(Refusal::BadName)]);
    assert!(odd.exists());
    stays(&other);
}

#[test]
fn a_link_goes_without_what_it_leads_to() {
    let dir = Dir::new();
    let file = dir.file("target/a.txt", 5);
    let link = dir.0.join("link");
    let made = Command::new("cmd").args(["/c", "mklink", "/J"]).args([&link, &dir.0.join("target")]).output();
    assert!(made.unwrap().status.success());
    let result = recycle(&[Item { path: wide(&link), is_dir: true, record: None }]);
    println!("{result:?}");
    assert_eq!(result, [Ok(())]);
    stays(&file);
    assert!(fs::symlink_metadata(&link).is_err());
    for (contents, note) in in_bin(&link) {
        fs::remove_dir(contents).unwrap();
        fs::remove_file(note).unwrap();
    }
    stays(&file);
}

#[test]
fn long_paths_go_or_stay_but_do_not_vanish() {
    let dir = Dir::new();
    let mut deep = PathBuf::from(format!(r"\\?\{}", dir.0.display()));
    (0..3).for_each(|_| deep.push("a long name ".repeat(9) + "x"));
    fs::create_dir_all(&deep).unwrap();
    let file = deep.join("a.txt");
    fs::write(&file, "text").unwrap();
    let plain = PathBuf::from(file.to_str().unwrap().trim_start_matches(r"\\?\"));
    assert!(plain.as_os_str().len() > 300);
    let result = recycle(&[Item { path: wide(&plain), is_dir: false, record: None }]);
    println!("a long path: {result:?}");
    if result[0].is_err() {
        assert!(file.exists());
        return;
    }
    assert!(!file.exists());
    // The Recycle Bin has the path in the long form.
    let found = in_bin(&file);
    assert_eq!(found.len(), 1);
    assert_eq!(fs::read(&found[0].0).unwrap(), b"text");
    // This is what Explorer does to restore it.
    let script = format!(
        "$i = (New-Object -ComObject Shell.Application).Namespace(10).Items() | ? Path -eq '{}'; \
         \"found $($i.Name)\"; $i.InvokeVerb('undelete')",
        found[0].0.display()
    );
    let mut restore = Command::new("powershell").args(["-NoProfile", "-Command", &script]).spawn().unwrap();
    for _ in 0..40 {
        if file.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    let _ = restore.kill();
    println!("it can be restored: {}", file.exists());
    if !file.exists() {
        take_out(&file);
    }
}

#[test]
fn protected_files_stay() {
    let dir = Dir::new();
    let file = dir.file(r"closed\a.txt", 5);
    let folder = dir.0.join("closed");
    let access = |change: &[&str]| {
        for path in [&file, &folder] {
            let out = Command::new("icacls").arg(path).args(change).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        }
    };
    // Everyone may read, and nobody may delete.
    access(&["/deny", "*S-1-1-0:(DE,DC)"]);
    let result = move_all(&[&file]);
    access(&["/remove:d", "*S-1-1-0"]);
    assert_eq!(result, [Err(Refusal::NeedsRights)]);
    stays(&file);
}

#[test]
fn network_folders_have_no_recycle_bin() {
    let dir = Dir::new();
    let file = dir.file("a.txt", 5);
    let path = dir.0.to_str().unwrap();
    let shared = PathBuf::from(format!(r"\\localhost\{}$\{}\a.txt", &path[..1], &path[3..]));
    if !is_elevated() || !shared.exists() {
        println!("no share to try it with");
        return;
    }
    assert_eq!(move_all(&[&shared]), [Err(Refusal::NoBin)]);
    stays(&file);
}

/// Changes the settings of the Recycle Bin for the drive in FX_DRIVE, and then moves
/// files with so many megabytes there, each on its own.
fn with_settings(settings: &[(&str, u32)], sizes: &[u64]) -> (Dir, Vec<Result<(), Refusal>>) {
    let drive = std::env::var("FX_DRIVE").expect("FX_DRIVE is a drive to change the settings of, like V:\\");
    let out = Command::new("mountvol").args([&drive, "/L"]).output().unwrap();
    let volume = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let id = &volume[volume.find('{').expect(&volume)..=volume.find('}').unwrap()];
    let key = format!(r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{id}");
    for (name, value) in settings {
        let value = value.to_string();
        let set = ["add", &key, "/v", name, "/t", "REG_DWORD", "/d", &value, "/f"];
        assert!(Command::new("reg").args(set).output().unwrap().status.success());
    }
    let dir = Dir::on(Path::new(&drive));
    let path = wide(&dir.0);
    println!("{:?}", fx_shell::bin_for(&path));
    let mut results = Vec::new();
    for &size in sizes {
        let file = dir.0.join(format!("{size}.bin"));
        File::create(&file).unwrap().set_len(size << 20).unwrap();
        results.extend(move_all(&[&file]));
        println!("{:?}", fx_shell::bin_for(&path));
        assert_eq!(file.exists(), results.last().unwrap().is_err());
    }
    let out = Command::new("reg").args(["delete", &key, "/f"]).output().unwrap();
    assert!(out.status.success());
    (dir, results)
}

#[test]
#[ignore = "changes the settings of the Recycle Bin"]
fn what_is_too_large_stays() {
    let (dir, results) = with_settings(&[("NukeOnDelete", 0), ("MaxCapacity", 100)], &[1, 97, 99, 101, 4000]);
    assert_eq!(results[..2], [Ok(()), Ok(())]);
    assert!(results[2..].iter().all(|r| *r == Err(Refusal::TooLarge)));
    // The first had to go for the second.
    assert!(in_bin(&dir.0.join("1.bin")).len() <= 1);
    println!("the first is still there: {}", !in_bin(&dir.0.join("1.bin")).is_empty());
    assert_eq!(take_out(&dir.0.join("97.bin")), 97 << 20);
}

#[test]
#[ignore = "fills the Recycle Bin"]
fn nothing_makes_way_for_what_comes_with_it() {
    let (dir, _) = with_settings(&[], &[]);
    let bin = fx_shell::bin_for(&wide(&dir.0)).unwrap();
    println!("{bin:?}");
    // Three that fit only two at a time, and a folder that is too large as a whole.
    let part = bin.capacity / 5 * 2;
    let make = |name: &str| {
        let path = dir.0.join(name);
        File::create(&path).unwrap().set_len(part).unwrap();
        path
    };
    fs::create_dir(dir.0.join("all")).unwrap();
    let files = ["a", "b", "c", r"all\1", r"all\2", r"all\3"].map(make);
    let folder = dir.0.join("all");
    let results = move_all(&[&files[0], &files[1], &files[2], &folder]);
    assert_eq!(results, [Ok(()), Ok(()), Err(Refusal::TooLarge), Err(Refusal::TooLarge)]);
    println!("{:?}", fx_shell::bin_for(&wide(&dir.0)));
    assert!(files[2].exists() && files[5].exists());
    assert_eq!([&files[0], &files[1]].map(|p| take_out(p)), [part; 2]);
}

#[test]
#[ignore = "changes the settings of the Recycle Bin"]
fn everything_stays_if_the_recycle_bin_is_off() {
    let (dir, results) = with_settings(&[("NukeOnDelete", 1), ("MaxCapacity", 1000)], &[1, 40]);
    assert_eq!(results, [Err(Refusal::NoBin), Err(Refusal::NoBin)]);
    stays(&dir.0.join("1.bin"));
}

#[test]
#[ignore = "opens windows"]
fn windows_open() {
    let dir = Dir::new();
    let (a, b) = (dir.file("a.fx-test", 5), dir.file("b.fx-test", 5));
    fx_shell::reveal(&[wide(&a), wide(&b)]).unwrap();
    fx_shell::properties(&wide(&a)).unwrap();
    fx_shell::open(&wide(&dir.0)).unwrap();
    fx_shell::open_recycle_bin().unwrap();
    assert!(fx_shell::open(&wide(&dir.0.join("missing.txt"))).is_err());
}
