//! With the real Finder and the real Trash. Uses only files that it makes itself.
#![cfg(target_os = "macos")]

use fx_shell::{Item, Refusal, has_left_trash, recycle};
use std::fs;
use std::path::{Path, PathBuf};

fn wide(path: &Path) -> Vec<u16> {
    path.to_str().unwrap().encode_utf16().collect()
}

fn item(path: &Path) -> Item {
    let is_dir = path.symlink_metadata().is_ok_and(|m| m.is_dir());
    Item { path: wide(path), is_dir, record: None }
}

/// A folder in the user's own, which goes away again.
struct Place(PathBuf);

impl Place {
    fn new(name: &str) -> Self {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let path = home.join(format!("fx-shell-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn file(&self, name: &str) -> PathBuf {
        let path = self.0.join(format!("fx-{}-{name}", std::process::id()));
        fs::write(&path, name).unwrap();
        path
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn in_trash(path: &Path) -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap()).join(".Trash").join(path.file_name().unwrap())
}

#[test]
fn files_and_folders_go_to_the_trash() {
    let place = Place::new("moves");
    let file = place.file("Räksmörgås 日本.txt");
    let folder = place.0.join(format!("fx-{}-folder", std::process::id()));
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("inside.txt"), "still here").unwrap();
    // Only the link goes, and not what it leads to.
    let target = place.file("target.txt");
    let link = place.0.join(format!("fx-{}-link", std::process::id()));
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert_eq!(recycle(&[item(&file), item(&folder), item(&link)]), [Ok(()), Ok(()), Ok(())]);
    assert!(!file.exists() && !folder.exists() && link.symlink_metadata().is_err() && target.exists());
    // Nothing is lost.
    assert_eq!(fs::read_to_string(in_trash(&file)).unwrap(), "Räksmörgås 日本.txt");
    assert_eq!(fs::read_to_string(in_trash(&folder).join("inside.txt")).unwrap(), "still here");
    assert!(in_trash(&link).symlink_metadata().unwrap().is_symlink());
    // They exist until the Trash is emptied.
    assert!(![&file, &folder, &link].iter().any(|p| has_left_trash(&wide(p))));
    fs::remove_file(in_trash(&file)).unwrap();
    assert!(has_left_trash(&wide(&file)) && !has_left_trash(&wide(&folder)));
    fs::remove_file(in_trash(&link)).unwrap();
    fs::remove_dir_all(in_trash(&folder)).unwrap();
    assert!(has_left_trash(&wide(&folder)) && !has_left_trash(&wide(&target)));
}

#[test]
fn what_cannot_go_stays() {
    let place = Place::new("stays");
    let missing = place.0.join("missing");
    assert_eq!(recycle(&[item(&missing)]), [Err(Refusal::NotThere)]);
    let file = place.file("a.txt");
    // Something else has its place by now.
    assert_eq!(recycle(&[Item { is_dir: true, ..item(&file) }]), [Err(Refusal::Different)]);
    // Only an administrator could change this folder.
    let system = Path::new("/private/etc/hosts");
    let result = recycle(&[item(system)]);
    assert!(matches!(result[..], [Err(Refusal::NeedsRights)]), "{result:?}");
    assert!(file.exists() && system.exists());
}

/// On a disk where nothing can be changed, and in one without a Trash. `FX_DISK` is where it is.
#[test]
#[ignore = "needs a disk of its own"]
fn a_disk_without_a_trash_keeps_everything() {
    let folder = PathBuf::from(std::env::var_os("FX_DISK").expect("a disk"));
    let file = folder.join("film.mp4");
    let result = recycle(&[item(&file)]);
    println!("{result:?}");
    assert!(result[0].is_err() && file.exists());
}

/// Opens windows, so not together with the others.
#[test]
#[ignore = "opens windows of Finder"]
fn finder_shows_things() {
    let place = Place::new("shows");
    let file = place.file("shown.txt");
    fx_shell::reveal(&[wide(&file)]).unwrap();
    fx_shell::properties(&wide(&file)).unwrap();
    fx_shell::open_recycle_bin().unwrap();
    assert!(fx_shell::reveal(&[wide(&place.0.join("missing"))]).is_err());
    std::thread::sleep(std::time::Duration::from_secs(5));
}
