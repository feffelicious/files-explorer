//! The full benchmark: measures everything, prints a summary, writes JSON.

use crate::external::{self, External, median};
use crate::measure::{self, Comparison, Run, WalkComparison};
use crate::{Args, Result, cores};
use fx_index::Tree;
use fx_ntfs::Batch;
use fx_volume::Source;
use fx_volume::mft::{Mft, Options};
use fx_volume::walk;
use serde::Serialize;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

#[derive(Serialize)]
struct Report {
    tool: String,
    system: System,
    volume: Volume,
    disk_floor: Vec<Floor>,
    raw: Method,
    /// Passing the results from the helper with administrator rights to the app.
    hand_over_ms: f64,
    layout_one_thread: Option<Method>,
    layout_parallel: Option<Method>,
    /// Raw scan (a) against the Windows call (b).
    raw_vs_layout: Option<Comparison>,
    tree: Vec<TreeBuild>,
    walk: Option<Walks>,
    external: Vec<External>,
    problems: Vec<String>,
}

#[derive(Serialize)]
struct System {
    os: String,
    cpu: String,
    cores: usize,
}

#[derive(Serialize)]
struct Volume {
    disk: String,
    bus: String,
    cluster_size: u32,
    record_size: u32,
    mft_bytes: u64,
    mft_fragments: usize,
    mft_bytes_read: u64,
    files: u64,
    folders: u64,
    extra_links: u64,
    allocated_bytes: u64,
    used_bytes: u64,
    unplaced: u64,
    unplaced_bytes: u64,
    torn_records: u64,
    damaged_records: u64,
    index_bytes_per_node: f64,
}

/// Reading the MFT from the disk without parsing it. The raw scan cannot be faster.
/// The Windows call can, when Windows already holds the MFT in memory.
#[derive(Serialize)]
struct Floor {
    readers: usize,
    chunk_kib: usize,
    ms: f64,
    gb_per_s: f64,
}

#[derive(Serialize)]
struct Method {
    threads: usize,
    readers: Option<usize>,
    chunk_kib: Option<usize>,
    /// The first run, not part of the median. For the Windows call it is the one
    /// that profits least from the MFT being cached in memory by earlier runs.
    first_ms: f64,
    median_ms: f64,
    runs: Vec<Run>,
}

/// Building the folder tree from the same records, on one core and on all.
#[derive(Serialize)]
struct TreeBuild {
    threads: usize,
    ms: f64,
    steps_ms: Vec<(&'static str, f64)>,
}

fn tree_builds(batches: &[Batch]) -> Vec<TreeBuild> {
    println!("\nBuilding the folder tree");
    let mut all = Vec::new();
    for threads in [1, cores().min(16)] {
        // The best of three.
        let runs = (0..3).map(|_| {
            let copy = batches.to_vec();
            let start = Instant::now();
            let (tree, steps) = Tree::build_timed(copy, threads);
            let ms = measure::ms(start.elapsed());
            drop(tree);
            let steps_ms = steps.into_iter().map(|(name, d)| (name, measure::ms(d))).collect();
            TreeBuild { threads, ms, steps_ms }
        });
        let best = runs.min_by(|a, b| a.ms.total_cmp(&b.ms)).expect("three runs");
        let steps: Vec<_> = best.steps_ms.iter().map(|(name, ms)| format!("{name} {ms:.0}")).collect();
        println!("  {threads:>2} threads {:>21.0} ms   ({})", best.ms, steps.join(", "));
        all.push(best);
    }
    all
}

/// Listing every folder, which is what is left without administrator rights.
/// This program has them here, so it can read more folders than it could without.
#[derive(Serialize)]
struct Walks {
    default_threads: usize,
    /// (threads, milliseconds), the better of two runs each.
    runs: Vec<(usize, f64)>,
    files: u64,
    folders: u64,
    unreadable: usize,
    /// The last run in full.
    last: Run,
    allocated_bytes: u64,
    against_mft: WalkComparison,
}

fn walks(target: &str, mft: &Tree, problems: &mut Vec<String>) -> Option<Walks> {
    let root = format!("{}\\", target.trim_end_matches(['\\', '/']));
    let root = Path::new(&root);
    let default_threads = walk::threads_for(root);
    println!("\nDirectory walk, the way to scan without administrator rights");
    let mut counts = vec![4, 8, 16, 32, default_threads];
    counts.sort_unstable();
    counts.dedup();
    counts.retain(|&c| c <= default_threads * 4);
    let mut runs = Vec::new();
    let mut last = None;
    for threads in counts {
        let mut best = f64::MAX;
        for _ in 0..2 {
            match measure::walk(root, threads) {
                Ok((run, tree)) => {
                    best = best.min(run.total_ms);
                    last = Some((run, tree));
                }
                Err(e) => {
                    problems.push(format!("directory walk: {e}"));
                    return None;
                }
            }
        }
        println!("  {threads:>2} threads {best:>21.0} ms");
        runs.push((threads, best));
    }
    let (run, tree) = last?;
    if let Some(text) = run.asked() {
        println!("  {text}");
    }
    let c = measure::compare_walk(mft, &tree);
    let on_disk = tree.allocated.get(tree.root as usize).copied().unwrap_or(0);
    println!(
        "  {:.2} GB in {} files; {} folders could not be read",
        gb(on_disk),
        tree.totals.files,
        tree.unreadable.len()
    );
    println!(
        "  Missing {} names with {:.2} GB; {} new; size differs for {}",
        c.only_in_mft,
        gb(c.only_in_mft_bytes),
        c.only_in_walk,
        c.size_differs
    );
    println!(
        "  Size on disk differs for {}: {:.3} GB too much, {:.3} GB too little",
        c.allocated_differs,
        gb(c.allocated_over),
        gb(c.allocated_under)
    );
    for u in &c.under {
        let nothing = if u.nothing { ", nothing found" } else { "" };
        println!("    {:.3} GB in {} files, attributes {:#x}{nothing}", gb(u.bytes), u.files, u.attributes);
    }
    Some(Walks {
        default_threads,
        runs,
        files: tree.totals.files,
        folders: tree.totals.folders,
        unreadable: tree.unreadable.len(),
        last: run,
        allocated_bytes: on_disk,
        against_mft: c,
    })
}

impl Method {
    fn new(threads: usize, raw: Option<Options>, mut runs: Vec<Run>) -> Self {
        let first_ms = runs.remove(0).total_ms;
        let totals: Vec<_> = runs.iter().map(|r| r.total_ms).collect();
        Self {
            threads,
            readers: raw.map(|o| o.readers),
            chunk_kib: raw.map(|o| o.chunk / 1024),
            first_ms,
            median_ms: median(&totals),
            runs,
        }
    }
}

pub fn full(target: &str, source: &Source, mft: &Mft, args: &Args) -> Result<()> {
    let runs = args.runs.unwrap_or(5);
    let mut problems = Vec::new();
    let system = System { os: os(), cpu: cpu(), cores: cores() };
    println!("{} | {} | {} threads", system.os, system.cpu, system.cores);
    let (disk, bus) = disk(source, mft);
    println!("{disk} ({bus}) | MFT {:.2} GB in {} piece(s)\n", gb(mft.size), mft.fragments());

    println!("Disk floor: reading the MFT from disk, no parsing");
    let mut floor = Vec::new();
    for chunk_kib in [1024, 4096] {
        for readers in [1, 2, 4, 8, 16, 32] {
            let o = Options { readers, parsers: 0, chunk: chunk_kib * 1024, skip_unused: !args.read_all };
            // The better of two: the floor is about what the disk can do.
            let (a, b) = (mft.read_only(o)?, mft.read_only(o)?);
            let best = a.elapsed.min(b.elapsed);
            let f = Floor {
                readers,
                chunk_kib,
                ms: measure::ms(best),
                gb_per_s: a.bytes_read as f64 / 1e9 / best.as_secs_f64(),
            };
            println!("  {readers:>2} x {chunk_kib:>4} KiB   {:>8.0} ms   {:>5.2} GB/s", f.ms, f.gb_per_s);
            floor.push(f);
        }
    }
    let best = floor.iter().min_by(|a, b| a.ms.total_cmp(&b.ms)).expect("at least one floor run");
    let measured = Options { readers: best.readers, chunk: best.chunk_kib * 1024, ..Options::suggested(mft) };
    let (floor_ms, options) = (best.ms, args.options(measured));

    println!("\nFull scans, including the folder tree");
    let mut raw_runs = Vec::new();

    let mut tree = Tree::default();
    let layout_threads = args.parsers.unwrap_or_else(cores);
    let (mut one, mut many) = (Vec::new(), Vec::new());
    let mut layout_works = cfg!(windows) && source.is_live();
    // Methods take turns, so that background load hits them alike. Round 0 is reported apart.
    for _ in 0..=runs {
        let (run, t) = measure::raw(source, |_| options)?;
        tree = t;
        raw_runs.push(run);

        for (threads, list) in [(1, &mut one), (layout_threads, &mut many)] {
            if !layout_works {
                continue;
            }
            match layout(source, threads) {
                Ok((run, _)) => list.push(run),
                Err(e) => {
                    problems.push(format!("file layout query with {threads} thread(s): {e}"));
                    layout_works = false;
                }
            }
        }
    }
    let raw = Method::new(options.parsers, Some(options), raw_runs);

    let of = |threads, runs: Vec<Run>| (runs.len() > 1).then(|| Method::new(threads, None, runs));
    let (one, many) = (of(1, one), of(layout_threads, many));
    line("raw MFT", &raw);

    for (name, m) in [("Windows call, 1 thread", &one), ("Windows call, parallel", &many)] {
        if let Some(m) = m {
            line(name, m);
        }
    }

    let batches = mft.scan(options)?.batches;
    // The best of three.
    let mut hand_over_ms = f64::MAX;
    for _ in 0..3 {
        hand_over_ms = hand_over_ms.min(measure::ms(measure::hand_over(&batches)?));
    }
    println!("\nPassing the results from the helper to the app: {hand_over_ms:.0} ms, partly while reading");
    let tree_builds = tree_builds(&batches);
    let raw_vs_layout =
        if layout_works { cross_check(mft, source, options, layout_threads, &mut problems) } else { None };

    let scan = mft.read_only(options)?;
    let t = &tree.totals;
    let used = mft.used_bytes()?;
    let volume = Volume {
        disk,
        bus,
        cluster_size: mft.geometry.cluster_size,
        record_size: mft.geometry.record_size,
        mft_bytes: mft.size,
        mft_fragments: mft.fragments(),
        mft_bytes_read: scan.bytes_read,
        files: t.files,
        folders: t.folders,
        extra_links: t.extra_links,
        allocated_bytes: t.allocated,
        used_bytes: used,
        unplaced: t.unplaced,
        unplaced_bytes: t.unplaced_allocated,
        torn_records: t.stats.torn,
        damaged_records: t.stats.damaged,
        index_bytes_per_node: (tree.bytes() as f64 / tree.len().max(1) as f64 * 10.0).round() / 10.0,
    };

    let mut external = Vec::new();
    if let Some(path) = &args.wiztree {
        println!("\nWhole programs, from launch to exit, taking turns with WizTree");
        let mut own = vec!["scan".to_owned(), target.to_owned()];
        for (option, value) in [
            ("--readers", options.readers),
            ("--parsers", options.parsers),
            ("--chunk-kib", options.chunk / 1024),
        ] {
            own.extend([option.to_owned(), value.to_string()]);
        }
        match external::against_wiztree(Path::new(path), target, &own, true, runs) {
            Ok(list) => external = list,
            Err(e) => problems.push(format!("WizTree: {e}")),
        }
        external::print(&external);
    }

    let walk = if source.is_live() { walks(target, &tree, &mut problems) } else { None };

    println!("\nResult");
    let count = (volume.files + volume.folders) as f64;
    println!("  {} files, {} folders, {} extra hard links", volume.files, volume.folders, volume.extra_links);
    println!(
        "  {:.0} ms per million files; the disk floor is {floor_ms:.0} ms of {:.0} ms",
        raw.median_ms / count * 1e6,
        raw.median_ms
    );
    let gap = used as f64 - t.allocated as f64;
    println!(
        "  Found {:.2} GB of {:.2} GB used: {:.3}% not accounted for",
        gb(t.allocated),
        gb(used),
        (gap / used.max(1) as f64 * 100.0).abs()
    );
    println!("  Index: {} bytes per name", volume.index_bytes_per_node);
    let reread: u64 = raw.runs.iter().map(|r| r.reread).sum();
    if reread + t.stats.torn + t.stats.damaged > 0 {
        println!(
            "  Records caught mid-write: {reread} read again in all runs, {} lost in the last. Damaged: {}",
            t.stats.torn, t.stats.damaged
        );
    }
    if let Some(c) = &raw_vs_layout {
        println!(
            "  Raw against Windows call: {} / {} files, differing in size {}, size on disk {}, names {}",
            c.files_a, c.files_b, c.size_differs, c.allocated_differs, c.links_differ
        );
    }
    for p in &problems {
        println!("  Problem: {p}");
    }

    let tool = format!("fxbench {}", env!("CARGO_PKG_VERSION"));
    let report = Report {
        tool,
        system,
        volume,
        disk_floor: floor,
        raw,
        hand_over_ms,
        layout_one_thread: one,
        layout_parallel: many,
        raw_vs_layout,
        tree: tree_builds,
        walk,
        external,
        problems,
    };
    let stem: String = Path::new(target)
        .file_name()
        .map_or(target.into(), |n| n.to_string_lossy())
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let stem =
        if stem.is_empty() { target.chars().filter(char::is_ascii_alphanumeric).collect() } else { stem };
    let file = format!("fxbench-{stem}.json");
    std::fs::write(&file, serde_json::to_string_pretty(&report)?)?;
    println!("\nWritten to {file}");
    Ok(())
}

fn gb(bytes: u64) -> f64 {
    bytes as f64 / 1e9
}

fn spread(values: &[f64]) -> String {
    let (min, max) = values.iter().fold((f64::MAX, 0f64), |(a, b), &v| (a.min(v), b.max(v)));
    format!("({min:.0} to {max:.0})")
}

fn line(name: &str, m: &Method) {
    let pick = |f: fn(&Run) -> f64| median(&m.runs.iter().map(f).collect::<Vec<_>>());
    let totals: Vec<_> = m.runs.iter().map(|r| r.total_ms).collect();
    println!(
        "  {name:<24}{:>8.0} ms   {:<16} first {:.0}, read and parse {:.0}, tree {:.0}",
        m.median_ms,
        spread(&totals),
        m.first_ms,
        pick(|r| r.scan_ms),
        pick(|r| r.tree_ms)
    );
}

#[cfg(windows)]
fn layout(source: &Source, threads: usize) -> std::io::Result<(Run, Tree)> {
    measure::layout(source, threads)
}

#[cfg(not(windows))]
fn layout(_: &Source, _: usize) -> std::io::Result<(Run, Tree)> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(windows)]
fn cross_check(
    mft: &Mft,
    source: &Source,
    options: Options,
    threads: usize,
    problems: &mut Vec<String>,
) -> Option<Comparison> {
    let both = mft.scan(options).and_then(|raw| {
        let layout = fx_volume::layout::scan(source, mft.records(), threads, 4 << 20)?;
        Ok(measure::compare(&raw.batches, &layout.batches))
    });
    both.map_err(|e| problems.push(format!("cross-check: {e}"))).ok()
}

#[cfg(not(windows))]
fn cross_check(_: &Mft, _: &Source, _: Options, _: usize, _: &mut Vec<String>) -> Option<Comparison> {
    None
}

#[cfg(windows)]
fn disk(source: &Source, _: &Mft) -> (String, String) {
    source
        .open()
        .and_then(|r| fx_volume::win::disk(r.file()))
        .unwrap_or_else(|_| ("unknown disk".into(), "unknown".into()))
}

#[cfg(not(windows))]
fn disk(_: &Source, _: &Mft) -> (String, String) {
    ("image file".into(), "file".into())
}

fn os() -> String {
    let version = if cfg!(windows) {
        Command::new("cmd").args(["/c", "ver"]).output()
    } else {
        Command::new("uname").arg("-sr").output()
    };
    let text = version.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned()).unwrap_or_default();
    if text.is_empty() { std::env::consts::OS.into() } else { text }
}

fn cpu() -> String {
    if let Ok(id) = std::env::var("PROCESSOR_IDENTIFIER") {
        return id;
    }
    let info = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let name = info.lines().find(|l| l.starts_with("model name")).and_then(|l| l.split(": ").nth(1));
    name.unwrap_or("unknown CPU").to_owned()
}
