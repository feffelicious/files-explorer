//! Follows a folder in use without administrator rights, and checks the result against new scans.

use crate::Result;
use crate::stir::{Probes, Stir};
use fx_index::{Live, Tree};
use fx_volume::walk::{threads_for, walk};
use fx_volume::watch::trace::note;
use fx_volume::watch::{Follower, Remote, Watch};
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// If there is no news for so long, nothing is on its way any more ...
const QUIET: Duration = Duration::from_millis(1500);
/// ... but elsewhere on the drive there may always be some.
const AT_MOST: Duration = Duration::from_secs(20);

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
    let result = check(folder, &mut stir, files, seconds);
    stir.remove();
    result
}

fn check(folder: &Path, stir: &mut Stir, files: u32, seconds: u64) -> Result<()> {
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
        let (applied, asks) = f.live.look(&mut f.tree, &seen);
        for (what, all) in
            [("gone", &applied.removed), ("new", &applied.added), ("changed", &applied.changed)]
        {
            for &n in all.iter().filter(|&&n| f.tree.is_dir(n)) {
                let name = String::from_utf8_lossy(f.tree.name(n)).into_owned();
                note(format!("tree: {what} {name} ({})", f.tree.record[n as usize]));
            }
        }
        for a in &asks {
            note(format!(
                "tree asks for {} deep {} again {}",
                String::from_utf8_lossy(&a.path),
                a.deep,
                a.again
            ));
        }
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

/// Everything about the folders in question.
fn explain(here: &[String]) {
    let mut ids: Vec<String> = Vec::new();
    let number = |name: &str| -> Option<String> {
        let digits: String = name.trim_start_matches('x').chars().take_while(char::is_ascii_digit).collect();
        (digits.len() >= 2).then_some(digits)
    };
    for line in here.iter().take(3) {
        let path = line.split(": ").next().unwrap_or_default();
        ids.extend(path.trim().split('\\').rev().take(3).filter_map(number));
    }
    fx_volume::watch::trace::with(|log| {
        let first = log.first().map(|l| l.0);
        let has = |text: &str, ids: &[String]| {
            text.split(|c: char| !c.is_ascii_digit()).any(|part| ids.iter().any(|id| id == part))
        };
        // The names that they had before.
        for (_, text) in log.iter().rev().filter(|(_, t)| t.starts_with("do: rename")) {
            let Some((from, to)) = text.trim_start_matches("do: rename ").split_once(" => ") else {
                continue;
            };
            let last = |p: &str| p.rsplit('\\').next().and_then(number);
            if last(to).is_some_and(|id| ids.contains(&id)) {
                ids.extend(last(from).filter(|id| !ids.contains(id)).into_iter().collect::<Vec<_>>());
            }
        }
        println!("TRACE of {ids:?}, {} lines in all", log.len());
        let mut lines = 0;
        for (at, text) in log.iter().filter(|(_, t)| has(t, &ids)) {
            lines += 1;
            if lines > 1500 {
                break;
            }
            let short = text.replace(&"x".repeat(20), "").replace("xxxx", "");
            println!("T {:9.3} {short}", at.duration_since(first.unwrap()).as_secs_f64() * 1e3);
        }
        println!("END OF TRACE");
    });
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
    let mut say = |path: &str, text: String| {
        if path.contains(&own) { &mut here } else { &mut elsewhere }.push(format!("  {path}: {text}"));
    };
    for (path, x) in &a {
        match b.get(path) {
            None => say(path, format!("only followed, {x:?}")),
            Some(y) if x == y => {}
            Some(y) => match (x, y) {
                (Some(x), Some(y)) if x.is_dir && *x == (Facts { modified: x.modified, ..*y }) => dates += 1,
                _ => say(path, format!("followed {x:?}, scanned {y:?}")),
            },
        }
    }
    for (path, y) in b.iter().filter(|(path, _)| !a.contains_key(*path)) {
        say(path, format!("only scanned, {y:?}"));
    }
    println!(
        "{what}: {} names, {} differences in the folder itself, {} elsewhere, {dates} dates of folders",
        b.len(),
        here.len(),
        elsewhere.len()
    );
    for line in here.iter().take(12).chain(elsewhere.iter().take(12)) {
        println!("{line}");
    }
    if !here.is_empty() {
        explain(&here);
    }
    Ok(here.len())
}
