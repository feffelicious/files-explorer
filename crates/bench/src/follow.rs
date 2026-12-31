//! Follows a volume in use through its journal, and checks the result against new scans.

use crate::Result;
use crate::stir::{Probes, Stir};
use fx_index::{Live, NONE, Tree};
use fx_volume::Source;
use fx_volume::journal::{self, Follower, Position, Problem};
use fx_volume::mft::{Mft, Options};
use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(250);
/// How long it can take until everything is as it stays if nothing happens any more.
const SETTLED: Duration = Duration::from_secs(17);

/// A tree, and what it takes to keep it up to date.
struct Followed {
    tree: Tree,
    live: Live,
    position: Position,
    applying: Duration,
    changes: usize,
}

fn why(e: std::io::Error) -> String {
    match Problem::of(&e) {
        Some(Problem::NoJournal) => "Windows keeps no journal of this drive".into(),
        Some(Problem::TooOld) => "the journal does not go back that far".into(),
        Some(Problem::Removed) => "the drive was about to be taken out".into(),
        None => format!("cannot follow the journal: {e}"),
    }
}

fn scan(source: &Source) -> Result<Tree> {
    let mft = Mft::open(source)?;
    Ok(Tree::build(mft.scan(Options::suggested(&mft))?.batches))
}

impl Followed {
    /// Applies all that is known by now.
    fn catch_up(&mut self, follower: &mut Follower, probes: &Probes) -> Result<()> {
        loop {
            let news = follower.read().map_err(why)?;
            let start = Instant::now();
            self.live.apply(&mut self.tree, &news.records, &news.now);
            self.applying += start.elapsed();
            self.changes += news.records.len();
            self.position = news.position;
            probes.arrived(&news.now.names);
            if news.up_to_date {
                return Ok(());
            }
        }
    }
}

pub fn run(drive: &str, folder: Option<&Path>, files: u32, seconds: u64) -> Result<()> {
    let source = Source::new(drive);
    let Some(folder) = folder else { return watch(&source, seconds) };
    let mut stir = Stir::new(folder)?;
    let result = check(drive, &source, &mut stir, files, seconds);
    stir.remove();
    result
}

/// Scans a drive, and then says what changes.
fn watch(source: &Source, seconds: u64) -> Result<()> {
    let probes = Probes::default();
    let (mut follower, mut followed) = start(source, &probes)?;
    let begin = Instant::now();
    while begin.elapsed() < Duration::from_secs(seconds) {
        std::thread::sleep(POLL);
        let before = followed.changes;
        followed.catch_up(&mut follower, &probes)?;
        if followed.changes > before {
            println!("{:5.1} s  {} files", begin.elapsed().as_secs_f32(), followed.changes - before);
        }
    }
    Ok(())
}

fn start(source: &Source, probes: &Probes) -> Result<(Follower, Followed)> {
    let begin = Instant::now();
    let position = journal::start(source).map_err(why)?;
    let noted = begin.elapsed();
    let tree = scan(source)?;
    let scanned = begin.elapsed();
    let begin = Instant::now();
    let live = Live::new(&tree);
    let ready = begin.elapsed();
    let mut followed = Followed { tree, live, position, applying: Duration::ZERO, changes: 0 };
    let begin = Instant::now();
    let mut follower = Follower::open(source, position).map_err(why)?;
    followed.catch_up(&mut follower, probes)?;
    probes.start_timing();
    println!(
        "Scanned {} names in {:.0} ms, {:.0} of them to look into the journal. Ready to follow after {:.0} ms more. Around the scan {} files changed: {:.0} ms",
        followed.tree.len(),
        scanned.as_secs_f64() * 1e3,
        noted.as_secs_f64() * 1e3,
        ready.as_secs_f64() * 1e3,
        followed.changes,
        begin.elapsed().as_secs_f64() * 1e3,
    );
    Ok((follower, followed))
}

fn check(drive: &str, source: &Source, stir: &mut Stir, files: u32, seconds: u64) -> Result<()> {
    let probes = Probes::default();
    let stop = AtomicBool::new(false);
    let mut wrong = 0;

    // The changes begin before the scan, and go on during it and after it.
    let (mut follower, mut followed) = std::thread::scope(|s| {
        let thread = s.spawn(|| stir.run(&stop, &probes));
        let result = (|| -> Result<_> {
            std::thread::sleep(Duration::from_secs(2));
            let (mut follower, mut followed) = start(source, &probes)?;
            let begin = Instant::now();
            while begin.elapsed() < Duration::from_secs(seconds) {
                std::thread::sleep(POLL);
                followed.catch_up(&mut follower, &probes)?;
            }
            Ok((follower, followed))
        })();
        stop.store(true, Relaxed);
        let _ = thread.join();
        result
    })?;
    println!("{}", stir.summary());
    let name = stir.compressed()?;
    let begin = Instant::now();
    let mut sizes = Vec::new();
    while begin.elapsed() < SETTLED {
        std::thread::sleep(POLL);
        followed.catch_up(&mut follower, &probes)?;
        let tree = &followed.tree;
        let node = (0..tree.len()).find(|&n| tree.name(n as u32) == name.as_bytes());
        let size = node.map(|n| tree.allocated[n]);
        if sizes.last().is_none_or(|(_, last)| *last != size) {
            sizes.push((begin.elapsed().as_secs_f32(), size));
        }
    }
    println!("Size on disk of a compressed file, after so many seconds: {sizes:?}");
    println!("{}", probes.summary());
    wrong += probes.missing();
    println!("Applied {} changes in {:.1} ms", followed.changes, followed.applying.as_secs_f64() * 1e3);
    wrong += compare("While in use", drive, source, stir, &mut followed, &mut follower)?;

    // As if the app was closed for a while.
    drop(follower);
    let begin = Instant::now();
    stir.create_many(files)?;
    println!("Created {files} files in {:.1} s", begin.elapsed().as_secs_f32());
    let (changes, applying) = (followed.changes, followed.applying);
    let begin = Instant::now();
    let mut follower = Follower::open(source, followed.position).map_err(why)?;
    followed.catch_up(&mut follower, &probes)?;
    println!(
        "Caught up with {} changes in {:.0} ms, {:.0} of them to apply them",
        followed.changes - changes,
        begin.elapsed().as_secs_f64() * 1e3,
        (followed.applying - applying).as_secs_f64() * 1e3,
    );
    wrong += compare("After a break", drive, source, stir, &mut followed, &mut follower)?;

    stir.remove();
    followed.catch_up(&mut follower, &probes)?;
    wrong += compare("After deleting it all", drive, source, stir, &mut followed, &mut follower)?;
    if wrong > 0 { Err(format!("{wrong} differences in the folder itself").into()) } else { Ok(()) }
}

/// What a scan says about one name.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
struct Facts {
    size: u64,
    allocated: u64,
    modified: u64,
    attributes: u32,
    sequence: u16,
}

type Key<'a> = (u32, u32, &'a [u8]);

fn facts(tree: &Tree) -> HashMap<Key<'_>, (u32, Facts)> {
    let mut all = HashMap::with_capacity(tree.len());
    let mut todo = vec![tree.root];
    while let Some(n) = todo.pop() {
        let i = n as usize;
        let up = tree.parent[i];
        let key = (if up == NONE { NONE } else { tree.record[up as usize] }, tree.record[i], tree.name(n));
        let inside = |of: &[u64]| tree.children(n).map(|c| of[c as usize]).sum::<u64>();
        let own = Facts {
            size: tree.size[i].wrapping_sub(if tree.is_dir(n) { inside(&tree.size) } else { 0 }),
            allocated: tree.allocated[i].wrapping_sub(if tree.is_dir(n) {
                inside(&tree.allocated)
            } else {
                0
            }),
            modified: tree.modified[i],
            attributes: tree.attributes[i],
            sequence: tree.sequence[i],
        };
        all.insert(key, (n, own));
        todo.extend(tree.children(n));
    }
    all
}

/// Compares with a new scan. Gives the number of differences in the folder with the changes.
fn compare(
    what: &str,
    drive: &str,
    source: &Source,
    stir: &Stir,
    followed: &mut Followed,
    follower: &mut Follower,
) -> Result<usize> {
    // The scan reads the disk, so Windows has to write everything there first.
    let flush = Command::new("fsutil").args(["volume", "flush", drive]).output()?;
    if !flush.status.success() {
        return Err(format!("cannot flush: {}", String::from_utf8_lossy(&flush.stdout)).into());
    }
    let new = scan(source)?;
    followed.catch_up(follower, &Probes::default())?;

    let (a, b) = (facts(&followed.tree), facts(&new));
    let mut here = Vec::new();
    let mut elsewhere = Vec::new();
    // Windows writes these down later, and does not tell when.
    let mut dates = 0;
    let mut say = |tree: &Tree, node: u32, text: String| {
        let path = path(tree, node);
        let own = path.to_ascii_lowercase().contains(&stir.name().to_ascii_lowercase());
        if own { &mut here } else { &mut elsewhere }.push(format!("  {path}: {text}"));
    };
    for (key, (node, x)) in &a {
        match b.get(key) {
            None => say(&followed.tree, *node, format!("only followed, {x:?}")),
            Some((_, y)) if followed.tree.is_dir(*node) && *x == (Facts { modified: x.modified, ..*y }) => {
                dates += usize::from(x.modified != y.modified);
            }
            Some((_, y)) if x != y => say(&followed.tree, *node, format!("followed {x:?}, scanned {y:?}")),
            _ => {}
        }
    }
    for (key, (node, y)) in b.iter().filter(|(key, _)| !a.contains_key(*key)) {
        say(&new, *node, format!("only scanned, record {}, {y:?}", key.1));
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
    Ok(here.len())
}

fn path(tree: &Tree, mut node: u32) -> String {
    let mut out = String::new();
    while node != NONE && node != tree.root {
        out = format!("\\{}{out}", String::from_utf8_lossy(tree.name(node)));
        node = tree.parent[node as usize];
    }
    out
}
