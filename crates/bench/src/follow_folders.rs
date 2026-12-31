//! Follows a folder in use without administrator rights, and checks the result against new scans.

use crate::Result;
use crate::stir::{Probes, Stir};
use fx_index::{Live, Tree};
use fx_volume::walk::{threads_for, walk};
use fx_volume::watch::{Follower, Remote, Watch};
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// If there is no news for so long, nothing is on its way any more ...
const QUIET: Duration = Duration::from_millis(1500);
/// ... but elsewhere on the drive there may always be some.
const AT_MOST: Duration = Duration::from_secs(20);

/// From 1601 until 1970, in units of 100 ns.
const UNIX_IN_TICKS: u128 = 11_644_473_600 * 10_000_000;

struct Followed {
    tree: Tree,
    live: Live,
    /// When there was news, and whether that was all of it.
    last: Instant,
    all: bool,
    looks: usize,
    listed: usize,
    applying: Duration,
    longest: Duration,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Makes changes in a new folder in `within`, which is somewhere in `folder`.
pub fn run(folder: &Path, within: &Path, files: u32, seconds: u64) -> Result<()> {
    let mut stir = Stir::new(within)?;
    // On a Mac, all names of a file tell the same.
    stir.links_keep_dates = !cfg!(target_os = "macos");
    let result = check(folder, within, &mut stir, files, seconds);
    stir.remove();
    result
}

fn check(folder: &Path, within: &Path, stir: &mut Stir, files: u32, seconds: u64) -> Result<()> {
    let probes = Probes::default();
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        // The changes begin before the scan, and go on during it and after it.
        let changes = s.spawn(|| {
            stir.run(&stop, &probes);
            stir
        });
        std::thread::sleep(Duration::from_secs(2));
        let started = start(folder);
        if started.is_err() {
            stop.store(true, Relaxed);
        }
        let (mut follower, followed) = started?;
        let remote = follower.remote();
        probes.start_timing();
        let (for_news, probes) = (followed.clone(), &probes);
        let news = s.spawn(move || keep_up(&mut follower, &for_news, probes));
        let followed = &*followed;
        let result = (|| -> Result<usize> {
            std::thread::sleep(Duration::from_secs(seconds));
            stop.store(true, Relaxed);
            let stir = changes.join().map_err(|_| "making changes failed")?;
            println!("{}", stir.summary());
            let mut wrong = compare("While in use", folder, stir, followed)?;
            println!("{}", probes.summary());
            wrong += probes.missing();

            let begin = Instant::now();
            stir.create_many(files)?;
            println!("Created {files} files in {:.1} s", begin.elapsed().as_secs_f32());
            wrong += compare("After many at once", folder, stir, followed)?;
            stir.remove();
            wrong += compare("After deleting it all", folder, stir, followed)?;
            wrong += empty_folder(within, stir, followed)?;
            let f = lock(followed);
            println!(
                "Listed {} folders in {} rounds. To apply that took {:.0} ms, {:.1} at most",
                f.listed,
                f.looks,
                f.applying.as_secs_f64() * 1e3,
                f.longest.as_secs_f64() * 1e3
            );
            Ok(wrong)
        })();
        stop.store(true, Relaxed);
        remote.stop();
        news.join().map_err(|_| "following failed")??;
        match result? {
            0 => Ok(()),
            wrong => Err(format!("{wrong} differences in the folder itself").into()),
        }
    })
}

/// Whether an empty folder comes and goes. Gives the number of times it does not.
fn empty_folder(within: &Path, stir: &Stir, followed: &Mutex<Followed>) -> Result<usize> {
    let name = format!("{} empty", stir.name());
    let there = || {
        let f = lock(followed);
        (0..f.tree.len() as u32).any(|n| f.tree.name(n) == name.as_bytes() && !f.tree.is_gone(n))
    };
    let mut wrong = 0;
    for (what, expected) in [("made", true), ("deleted", false)] {
        let path = within.join(&name);
        if expected {
            std::fs::create_dir(path)?
        } else {
            std::fs::remove_dir(path)?
        }
        let begin = Instant::now();
        while there() != expected && begin.elapsed() < AT_MOST {
            std::thread::sleep(Duration::from_millis(20));
        }
        let took = begin.elapsed().as_secs_f32();
        let ok = there() == expected;
        println!("An empty folder was {what}: {} after {took:.1} s", if ok { "seen" } else { "NOT SEEN" });
        wrong += usize::from(!ok);
    }
    Ok(wrong)
}

fn start(folder: &Path) -> Result<(Follower, Arc<Mutex<Followed>>)> {
    let watch = Watch::start(folder).map_err(|e| format!("cannot follow this folder: {e}"))?;
    let begin = Instant::now();
    let mut scan = walk(folder, threads_for(folder))?;
    let known = scan.known.take().ok_or("the scan does not say how to go on")?;
    let tree = Tree::build(scan.batches);
    println!("Scanned {} names in {:.0} ms", tree.len(), begin.elapsed().as_secs_f64() * 1e3);
    let followed = Followed {
        live: Live::new(&tree),
        tree,
        last: Instant::now(),
        all: false,
        looks: 0,
        listed: 0,
        applying: Duration::ZERO,
        longest: Duration::ZERO,
    };
    Ok((watch.follow(known), Arc::new(Mutex::new(followed))))
}

/// Applies all news until it is stopped.
fn keep_up(follower: &mut Follower, followed: &Mutex<Followed>, probes: &Probes) -> io::Result<()> {
    let remote: Remote = follower.remote();
    loop {
        let seen = match follower.read() {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Ok(()),
            seen => seen?,
        };
        let mut f = lock(followed);
        let f = &mut *f;
        let start = Instant::now();
        let (_, asks) = f.live.look(&mut f.tree, &seen);
        let took = start.elapsed();
        f.applying += took;
        f.longest = f.longest.max(took);
        f.looks += 1;
        f.listed += seen.folders.len();
        f.last = Instant::now();
        f.all = seen.up_to_date && asks.is_empty();
        asks.into_iter().for_each(|a| remote.ask(a.path, a.deep, a.again));
        probes.arrived(&seen.names);
    }
}

/// What a scan says about one name.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
struct Facts {
    is_dir: bool,
    size: u64,
    allocated: u64,
    modified: u64,
    attributes: u32,
}

/// By path. For files with several names, Windows only keeps what it says in one of
/// the folders up to date, so those have none.
fn facts(tree: &Tree) -> HashMap<String, Option<Facts>> {
    let mut names = HashMap::<u32, u32>::new();
    for n in (0..tree.len()).filter(|&n| !tree.is_dir(n as u32)) {
        *names.entry(tree.record[n]).or_default() += 1;
    }
    let mut all = HashMap::with_capacity(tree.len());
    let mut todo = vec![(tree.root, String::new())];
    while let Some((n, path)) = todo.pop() {
        todo.extend(
            tree.children(n).map(|c| (c, format!("{path}\\{}", String::from_utf8_lossy(tree.name(c))))),
        );
        let (i, is_dir) = (n as usize, tree.is_dir(n));
        let own = |of: &[u64]| if is_dir { 0 } else { of[i] };
        let facts = (is_dir || names[&tree.record[i]] == 1).then(|| Facts {
            is_dir,
            size: own(&tree.size),
            allocated: own(&tree.allocated),
            modified: tree.modified[i],
            attributes: tree.attributes[i],
        });
        all.insert(path, facts);
    }
    all
}

/// Compares with a new scan. Gives the number of differences in the folder with the changes.
fn compare(what: &str, folder: &Path, stir: &Stir, followed: &Mutex<Followed>) -> Result<usize> {
    let begin = Instant::now();
    while begin.elapsed() < AT_MOST {
        std::thread::sleep(Duration::from_millis(100));
        let f = lock(followed);
        if f.all && f.last.max(begin).elapsed() > QUIET {
            break;
        }
    }
    let new = Tree::build(walk(folder, threads_for(folder))?.batches);
    let (a, b) = (facts(&lock(followed).tree), facts(&new));
    let own = stir.name();
    let (mut here, mut elsewhere) = (Vec::new(), Vec::new());
    // Windows writes these down later, and does not tell when.
    let mut dates = 0;
    // On such disks, macOS says nothing if only the date of a file changes.
    #[cfg(target_os = "macos")]
    let silent = fx_volume::mac::describe(folder).is_some_and(|v| v.file_system == "exFAT");
    #[cfg(not(target_os = "macos"))]
    let silent = false;
    // A Mac sets aside more than a file needs while it is written, and takes the rest
    // back later. It does not tell of that, and the date stays the same.
    let mut taken_back = 0;
    let less = |x: &Facts, y: &Facts| {
        let fits = x.allocated > y.allocated && y.allocated >= y.size;
        cfg!(target_os = "macos") && fits && *x == (Facts { allocated: x.allocated, ..*y })
    };
    // Windows only keeps what a folder says about a file up to date for the name
    // that is used. If that one is deleted, ReFS still has the old numbers with the
    // others, and so has a new scan.
    let mut outdated = 0;
    let is_right = |path: &str, x: &Facts| {
        let about = std::fs::metadata(folder.join(path.trim_start_matches('\\')));
        about.is_ok_and(|m| {
            let modified = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok());
            let modified = modified.map(|t| t.as_nanos() / 100 + UNIX_IN_TICKS);
            !x.is_dir && m.len() == x.size && modified == Some(x.modified.into())
        })
    };
    let mut say = |path: &str, text: String| {
        if path.contains(&own) { &mut here } else { &mut elsewhere }.push(format!("  {path}: {text}"));
    };
    // ReFS does not always tell when a folder is deleted. If nothing was in it,
    // nothing else says so either.
    #[cfg(target_os = "macos")]
    let is_refs = None;
    #[cfg(not(target_os = "macos"))]
    let is_refs = std::fs::canonicalize(folder).ok().and_then(|f| {
        let letter = f.to_string_lossy().trim_start_matches(r"\\?\").chars().next()?;
        Some(fx_volume::drives::volume(letter)?.file_system == "ReFS")
    });
    let mut with_files = HashSet::new();
    for (path, _) in a.iter().filter(|(_, x)| !x.is_some_and(|x| x.is_dir)) {
        let mut at = &path[..];
        while let Some((above, _)) = at.rsplit_once('\\')
            && with_files.insert(above)
        {
            at = above;
        }
    }
    let mut empty = 0;
    for (path, x) in &a {
        let is_empty = x.is_some_and(|x| x.is_dir) && !with_files.contains(&path[..]);
        match b.get(path) {
            None if is_empty && is_refs == Some(true) => empty += 1,
            None => say(path, format!("only followed, {x:?}")),
            Some(y) if x == y => {}
            Some(y) => match (x, y) {
                (Some(x), Some(y))
                    if (x.is_dir || silent) && *x == (Facts { modified: x.modified, ..*y }) =>
                {
                    dates += 1
                }
                (Some(x), Some(y)) if less(x, y) => taken_back += 1,
                (Some(x), Some(_)) if !cfg!(target_os = "macos") && is_right(path, x) => outdated += 1,
                _ => say(path, format!("followed {x:?}, scanned {y:?}")),
            },
        }
    }
    for (path, y) in b.iter().filter(|(path, _)| !a.contains_key(*path)) {
        say(path, format!("only scanned, {y:?}"));
    }
    println!(
        "{what}: {} names, {} differences in the folder itself, {} elsewhere, {dates} dates{}, \
         {outdated} files that the scan has old numbers of, {empty} empty folders that nobody said were deleted",
        b.len(),
        here.len(),
        elsewhere.len(),
        if silent { "" } else { " of folders" }
    );
    if taken_back > 0 {
        println!("  {taken_back} files take up less than when they were written");
    }
    for line in here.iter().take(12).chain(elsewhere.iter().take(12)) {
        println!("{line}");
    }
    Ok(here.len())
}
