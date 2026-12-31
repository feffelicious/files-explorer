//! Command-line benchmark for scanning NTFS volumes. Only `follow` with a folder writes, in one of its own.

mod external;
#[cfg(windows)]
mod follow;
#[cfg(any(windows, target_os = "macos"))]
mod follow_folders;
mod generate;
mod measure;
mod report;
#[cfg(any(windows, target_os = "macos"))]
mod stir;

use fx_volume::Source;
use fx_volume::mft::{Mft, Options};
use fx_volume::walk::threads_for;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const HELP: &str = "\
fxbench: how fast can this NTFS volume be scanned?

  fxbench C:                     Full benchmark. Prints a report and writes fxbench-C.json
  fxbench C: --wiztree PATH      Same, and also times WizTree64.exe on the same volume
  fxbench scan C:                One scan, for timing from outside
  fxbench walk FOLDER            Scan by listing folders, which needs no administrator.
                                 --wiztree PATH compares with WizTree doing the same
  fxbench time --runs 5 -- CMD   Time any other command
  fxbench gen FILE --files N     Create a synthetic volume image (sparse, about 1.1 KB per file)
  fxbench follow C:              Scan, and then say how many files change, for --seconds N
                                 --in FOLDER makes changes in a new folder there, measures how
                                 long the news of them takes, and compares with new scans
  fxbench follow FOLDER          The same for a folder, which needs no administrator.
                                 Makes its changes in FOLDER, or where --in says
  fxbench list TARGET            Print kind, size, size on disk and path of everything in a
                                 volume, or in a folder

Options for the full benchmark and for scan:
  --runs N         Measured runs per method (default 5)
  --readers N      Reads in flight (default: measured, or by drive for scan)
  --parsers N      Parser threads (default: number of cores)
  --threads N      Folders listed at the same time (default: depends on the drive)
  --chunk-kib N    Size of one read (default: measured, or by drive for scan)
  --read-all       Also read parts of the MFT that hold no files

A drive letter needs an administrator terminal. The volume is only read, never
written, except by follow with a folder, which deletes its own again. The JSON report holds counts and timings, but no file names.";

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Debug, Default)]
pub struct Args {
    words: Vec<String>,
    pub runs: Option<usize>,
    pub readers: Option<usize>,
    pub parsers: Option<usize>,
    pub chunk_kib: Option<usize>,
    pub threads: Option<usize>,
    pub files: Option<u32>,
    pub read_all: bool,
    pub wiztree: Option<String>,
    seconds: Option<usize>,
    folder: Option<PathBuf>,
    command: Vec<String>,
}

impl Args {
    fn parse(mut args: impl Iterator<Item = String>) -> Result<Self> {
        let mut a = Self::default();
        while let Some(arg) = args.next() {
            let mut number = || -> Result<usize> {
                let v = args.next().ok_or(format!("{arg} needs a number"))?;
                let n = v.replace('_', "").parse().map_err(|_| format!("{arg}: '{v}' is not a number"))?;
                if n == 0 { Err(format!("{arg} must be at least 1").into()) } else { Ok(n) }
            };
            match arg.as_str() {
                "--runs" => a.runs = Some(number()?),
                "--readers" => a.readers = Some(number()?.min(256)),
                "--parsers" => a.parsers = Some(number()?.min(256)),
                "--chunk-kib" => a.chunk_kib = Some(number()?.min(65536)),
                "--threads" => a.threads = Some(number()?.min(256)),
                "--files" => a.files = Some(u32::try_from(number()?)?),
                "--seconds" => a.seconds = Some(number()?),
                "--in" => a.folder = Some(args.next().ok_or("--in needs a folder")?.into()),
                "--read-all" => a.read_all = true,
                "--wiztree" => a.wiztree = Some(args.next().ok_or("--wiztree needs a path")?),
                "-h" | "--help" => a.words = vec!["help".into()],
                "--" => a.command = args.by_ref().collect(),
                _ if arg.starts_with("--") => return Err(format!("unknown option {arg}").into()),
                _ => a.words.push(arg),
            }
        }
        Ok(a)
    }

    /// What the command line says, and `other` for what it does not.
    pub fn options(&self, other: Options) -> Options {
        Options {
            readers: self.readers.unwrap_or(other.readers),
            parsers: self.parsers.unwrap_or(other.parsers),
            chunk: self.chunk_kib.map_or(other.chunk, |k| k * 1024),
            skip_unused: other.skip_unused && !self.read_all,
        }
    }
}

fn is_drive(target: &str) -> bool {
    matches!(target.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic())
}

/// `C:` alone would mean the current folder on that drive.
fn whole_drive(target: &str) -> PathBuf {
    if is_drive(target) { format!("{target}\\").into() } else { target.into() }
}

pub fn cores() -> usize {
    std::thread::available_parallelism().map_or(4, usize::from)
}

fn open(target: &str) -> Result<(Source, Mft)> {
    let source = Source::new(target);
    match Mft::open(&source) {
        Ok(mft) => Ok((source, mft)),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && source.is_live() => {
            Err("access denied. Reading a drive directly needs an administrator terminal: \
                 right-click Terminal and choose 'Run as administrator'"
                .into())
        }
        Err(e) => Err(format!("cannot read {target}: {e}").into()),
    }
}

fn run() -> Result<()> {
    let args = Args::parse(std::env::args().skip(1))?;
    let words: Vec<&str> = args.words.iter().map(String::as_str).collect();
    match words[..] {
        [] | ["help"] => println!("{HELP}"),
        ["scan", target] => {
            let run = measure::raw(&Source::new(target), |mft| args.options(Options::suggested(mft)));
            match run {
                Ok((run, tree)) => {
                    println!("{} files in {:.0} ms", tree.totals.files, run.total_ms);
                    let nodes = tree.len().max(1) as f64;
                    print!("Index: {:.1} bytes per name", tree.bytes() as f64 / nodes);
                    match measure::peak_memory() {
                        Some(peak) => println!(", at most {} MB in use during the scan", peak / 1_000_000),
                        None => println!(),
                    }
                }
                Err(e) => {
                    // Gives the friendlier message when the reason is missing rights.
                    open(target)?;
                    return Err(e.into());
                }
            }
        }
        ["time"] => external::time_command(&args.command, args.runs.unwrap_or(5))?,
        ["gen", file] => generate::image(file.as_ref(), args.files.unwrap_or(1_000_000))?,
        ["walk", folder] => {
            let folder = &whole_drive(folder);
            let threads = args.threads.unwrap_or_else(|| threads_for(folder));
            let (run, tree) = measure::walk(folder, threads)?;
            let root = tree.root as usize;
            println!(
                "{} files and {} folders in {:.0} ms with {threads} threads, about {:.2} GB on disk",
                tree.totals.files,
                tree.totals.folders,
                run.total_ms,
                tree.allocated[root] as f64 / 1e9
            );
            if let Some(text) = run.asked() {
                println!("{text}");
            }
            if !tree.unreadable.is_empty() {
                println!("{} folders could not be read", tree.unreadable.len());
            }
            if let Some(wiztree) = &args.wiztree {
                println!("\nWhole programs, from launch to exit, taking turns with WizTree");
                let target = folder.to_string_lossy();
                let own = ["walk", &target, "--threads", &threads.to_string()].map(str::to_owned);
                let runs = args.runs.unwrap_or(5);
                external::print(&external::against_wiztree(Path::new(wiztree), &target, &own, false, runs)?);
            }
        }
        #[cfg(any(windows, target_os = "macos"))]
        ["follow", target] => {
            let (files, seconds) = (args.files.unwrap_or(50_000), args.seconds.unwrap_or(20) as u64);
            if !is_drive(target) {
                let folder = Path::new(target);
                return follow_folders::run(folder, args.folder.as_deref().unwrap_or(folder), files, seconds);
            }
            open(target)?;
            #[cfg(windows)]
            follow::run(target, args.folder.as_deref(), files, seconds)?;
        }
        ["list", target] if Path::new(target).is_dir() && !is_drive(target) => {
            let folder = Path::new(target);
            measure::print(&measure::walk(folder, args.threads.unwrap_or_else(|| threads_for(folder)))?.1)?;
        }
        ["list", target] => measure::list(&open(target)?.1)?,
        [target] => {
            let (source, mft) = open(target)?;
            report::full(target, &source, &mft, &args)?;
        }
        _ => return Err("too many arguments. Run fxbench without any to see the help".into()),
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("fxbench: {e}");
            ExitCode::FAILURE
        }
    }
}
