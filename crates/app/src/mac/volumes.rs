//! The volumes for the start page. There are no letters here, so a volume goes
//! by where it is.

use fx_volume::drives::{Kind, Volume};
use std::collections::HashSet;
use std::path::Path;
use std::sync::Mutex;

/// The few that there are stay in memory for good, which makes them easy to pass around.
pub type Id = &'static Path;

pub mod real {
    use super::*;

    pub fn letters() -> Vec<(Id, Kind)> {
        static KNOWN: Mutex<Option<HashSet<Id>>> = Mutex::new(None);
        let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
        let known = known.get_or_insert_default();
        let mut own = |at: std::path::PathBuf| {
            known.get(&*at).copied().unwrap_or_else(|| {
                let id: Id = Box::leak(at.into_boxed_path());
                known.insert(id);
                id
            })
        };
        fx_volume::mac::volumes().into_iter().map(|(at, kind)| (own(at), kind)).collect()
    }

    pub fn volume(id: Id) -> Option<Volume> {
        fx_volume::mac::describe(id)
    }
}

/// For pictures.
pub mod made_up {
    use super::*;

    pub const FIRST: &str = "/";

    pub fn letters() -> Vec<(Id, Kind)> {
        let all = [
            (FIRST, Kind::Fixed),
            ("/Volumes/Projects and photos", Kind::Removable),
            ("/Volumes/STICK", Kind::Removable),
            ("/Volumes/media", Kind::Network),
        ];
        all.map(|(at, kind)| (Path::new(at), kind)).into()
    }

    pub fn volume(id: Id) -> Option<Volume> {
        let (label, file_system, capacity, free) = match id.to_str()? {
            FIRST => ("Macintosh HD", "APFS", 994, 121),
            "/Volumes/Projects and photos" => ("Projects and photos", "APFS", 2000, 1293),
            "/Volumes/STICK" => ("STICK", "exFAT", 128, 93),
            _ => return None,
        };
        let gb = |n: u64| n * 1_000_000_000;
        let (label, file_system) = (label.to_owned(), file_system.to_owned());
        Some(Volume { label, file_system, serial: 0, capacity: gb(capacity), free: gb(free) })
    }
}
