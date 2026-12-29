//! `--test-scan C:` checks the helper without opening a window. For CI, where
//! nobody has to be asked for administrator rights.

use crate::disk::Disk;
use fx_index::{Live, Tree, store};
use fx_ipc::{Done, Session};
use fx_volume::mft::Mft;
use fx_volume::{Piece, Sink, Source, in_order};
use std::fmt::Write as _;
use std::io;
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const RESULT: &str = "files-explorer-scan.txt";

struct Outcome {
    took: Duration,
    done: Done,
    tree: Tree,
}

fn time(scan: impl FnOnce(Sink<'_>) -> io::Result<Done>) -> io::Result<Outcome> {
    let pieces = Mutex::new(Vec::<Piece>::new());
    let start = Instant::now();
    let done = scan(&|piece| {
        pieces.lock().unwrap().push(piece);
        ControlFlow::Continue(())
    })?;
    let took = start.elapsed();
    Ok(Outcome { took, done, tree: Tree::build(in_order(pieces.into_inner().unwrap())) })
}

/// Gives a report, and whether all went well.
pub fn scan(drive: char) -> (String, bool) {
    let mut out = String::new();
    let result = compare(drive, &mut out);
    if let Err(e) = &result {
        let _ = writeln!(out, "Failed: {e}");
    }
    (out, result.is_ok())
}

fn compare(drive: char, out: &mut String) -> io::Result<()> {
    // The first scan waits longer for its first data than later ones. For what?
    let source = Source::new(&format!("{drive}:"));
    for _ in 0..2 {
        let start = Instant::now();
        let reader = source.open()?;
        let open = start.elapsed().as_millis();
        reader.read_range(0, 512)?;
        let read = start.elapsed().as_millis();
        Mft::open(&source)?;
        let mft = start.elapsed().as_millis();
        let _ = writeln!(out, "Opened after {open} ms, first sector after {read}, MFT found after {mft}");
    }
    let start = Instant::now();
    let session = Arc::new(fx_ipc::start_helper(0)?);
    let _ = writeln!(out, "Helper ready after {} ms", start.elapsed().as_millis());
    for _ in 0..2 {
        stop(&session, drive, out)?;
    }
    // The first run finds nothing in memory, so take turns.
    let mut last = Vec::new();
    for _ in 0..2 {
        last.clear();
        let direct: &dyn Fn(Sink<'_>) -> io::Result<Done> = &|sink| fx_ipc::scan_volume(&source, sink);
        let helper: &dyn Fn(Sink<'_>) -> io::Result<Done> = &|sink| session.scan(drive, sink);
        for (name, way) in [("Direct", direct), ("Helper", helper)] {
            let o = time(way)?;
            let t = &o.tree.totals;
            let (ms, folders, bytes) = (o.took.as_millis(), t.folders, t.allocated);
            let _ = writeln!(out, "{name}: {ms} ms, {} files, {folders} folders, {bytes} bytes", t.files);
            last.push(o);
        }
    }
    // Other programs go on writing in between.
    let [a, b] = [&last[0], &last[1]].map(|o| (o.tree.totals.files + o.tree.totals.folders) as f64);
    if (a - b).abs() / a.max(1.0) > 0.001 || last[0].done.capacity != last[1].done.capacity {
        return Err(io::Error::other("the results differ"));
    }
    let last = last.pop().ok_or(io::ErrorKind::NotFound)?;
    reopen(&session, drive, last, out)
}

/// Keeps what was found, opens it again, and lets it catch up with 1000 new files.
fn reopen(session: &Arc<Session>, drive: char, found: Outcome, out: &mut String) -> io::Result<()> {
    const FILES: u64 = 1000;
    let folder = std::env::temp_dir().join("files-explorer-test");
    std::fs::create_dir_all(&folder)?;
    let path = folder.join("test.index");
    let mut start = Instant::now();
    let mut lap = || std::mem::replace(&mut start, Instant::now()).elapsed().as_millis();
    store::save(&path, b"", &found.tree)?;
    let (saved, len) = (lap(), std::fs::metadata(&path)?.len());
    for i in 0..FILES {
        std::fs::write(folder.join(format!("{i}.txt")), [1; 5000])?;
    }
    lap();
    let (tree, _) = store::load(&path)?;
    if tree != found.tree {
        return Err(io::Error::other("what was kept differs"));
    }
    drop((tree, found.tree));
    lap();
    let mut disk = Disk::new(format!("{drive}:"), store::load(&path)?.0, fx_volume::now());
    let opened = lap();
    let tree = Arc::get_mut(&mut disk.tree).ok_or(io::ErrorKind::Other)?;
    let mut live = Live::new(tree);
    let following = session.follow(drive, found.done.position.ok_or(io::ErrorKind::NotFound)?)?;
    let mut changed = 0;
    loop {
        let changes = following.next()?;
        changed += changes.records.len();
        live.apply(tree, &changes.records, &changes.now);
        if changes.up_to_date {
            break;
        }
    }
    let caught_up = lap();
    let _ = writeln!(
        out,
        "Kept in {saved} ms and {} MB, open after {opened} ms, caught up with {changed} changes after {caught_up} ms",
        len >> 20
    );
    // The test folder has the only files with such names.
    let test = (0..tree.len() as u32).find(|&n| tree.is_dir(n) && tree.name(n) == b"files-explorer-test");
    let there = test.map_or(0, |n| tree.files[n as usize].into());
    std::fs::remove_dir_all(&folder)?;
    if there != FILES + 1 {
        return Err(io::Error::other(format!("{there} new files instead of {}", FILES + 1)));
    }
    Ok(())
}

fn stop(session: &Session, drive: char, out: &mut String) -> io::Result<()> {
    let start = Instant::now();
    let first = OnceLock::new();
    let sink = |_| {
        first.get_or_init(|| start.elapsed().as_millis());
        ControlFlow::Break(())
    };
    match session.scan(drive, &sink) {
        Err(e) if e.kind() == io::ErrorKind::Interrupted => {
            let (first, end) = (first.get().copied().unwrap_or(0), start.elapsed().as_millis());
            let _ = writeln!(out, "Stopped after {} ms, {first} ms after the start", end - first);
            Ok(())
        }
        Err(e) => Err(e),
        Ok(_) => Err(io::Error::other("stopping did not work")),
    }
}
