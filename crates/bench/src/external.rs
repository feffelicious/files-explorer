//! Timing other programs, from launch to exit.

use crate::Result;
use crate::measure::ms;
use serde::Serialize;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Longer than any sensible scan. Guards against a program that stops to ask something.
const LIMIT: Duration = Duration::from_secs(180);

#[derive(Debug, Serialize)]
pub struct External {
    pub name: String,
    pub runs_ms: Vec<f64>,
}

pub fn time(command: &mut Command) -> Result<f64> {
    let start = Instant::now();
    let mut child = command.stdout(Stdio::null()).spawn()?;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() > LIMIT {
            child.kill()?;
            child.wait()?;
            return Err(format!("no answer after {} seconds, stopped it", LIMIT.as_secs()).into());
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    let elapsed = ms(start.elapsed());
    if status.success() { Ok(elapsed) } else { Err(format!("the program failed: {status}").into()) }
}

pub fn time_command(command: &[String], runs: usize) -> Result<()> {
    let [program, args @ ..] = command else {
        return Err("time needs a command after --".into());
    };
    let mut all = Vec::new();
    for i in 1..=runs {
        let t = time(Command::new(program).args(args))?;
        println!("run {i}: {t:.0} ms");
        all.push(t);
    }
    println!("median: {:.0} ms", median(&all));
    Ok(())
}

pub fn median(values: &[f64]) -> f64 {
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    match v.len() {
        0 => f64::NAN,
        n if n % 2 == 1 => v[n / 2],
        n => f64::midpoint(v[n / 2 - 1], v[n / 2]),
    }
}

/// Times WizTree and our own scan the same way, alternating: start the
/// program, scan the drive, exit. WizTree is asked to export a list that
/// matches nothing, so that writing the export costs next to no time.
/// `own` are the arguments that make this program do the same. With `admin`
/// WizTree reads the MFT, without it lists folders.
pub fn against_wiztree(
    wiztree: &Path,
    target: &str,
    own: &[String],
    admin: bool,
    runs: usize,
) -> Result<Vec<External>> {
    let export = std::env::temp_dir().join(format!("fxbench-{}.csv", std::process::id()));
    let this = std::env::current_exe()?;
    let (mut ours, mut theirs) = (Vec::new(), Vec::new());
    // The first round only warms up and is not counted.
    for round in 0..=runs {
        let mine = time(Command::new(&this).args(own))?;
        let mut c = Command::new(wiztree);
        wiztree_args(&mut c, target, &export, admin);
        let other = time(&mut c);
        let exported = std::fs::remove_file(&export).is_ok();
        let other = other?;
        if !exported {
            return Err("WizTree exited without writing its export, so its time means nothing".into());
        }
        if round > 0 {
            ours.push(mine);
            theirs.push(other);
        }
    }
    Ok(vec![
        External { name: format!("fxbench {}", own.first().map_or("", |o| o)), runs_ms: ours },
        External { name: "WizTree".into(), runs_ms: theirs },
    ])
}

pub fn print(all: &[External]) {
    for e in all {
        let (min, max) = e.runs_ms.iter().fold((f64::MAX, 0f64), |(a, b), &v| (a.min(v), b.max(v)));
        println!("  {:<24}{:>8.0} ms   ({min:.0} to {max:.0})", e.name, median(&e.runs_ms));
    }
}

fn wiztree_args(c: &mut Command, target: &str, export: &Path, admin: bool) {
    // A backslash just before a quote is easily taken as part of it.
    let target = target.trim_end_matches('\\');
    let args = [
        format!("\"{target}\""),
        format!("/export=\"{}\"", export.display()),
        format!("/admin={}", u8::from(admin)),
        "/filter=\"fxbench-matches-nothing\"".to_owned(),
    ];
    // WizTree expects quotes inside the argument, which normal quoting would escape.
    #[cfg(windows)]
    for a in args {
        std::os::windows::process::CommandExt::raw_arg(c, a);
    }
    #[cfg(not(windows))]
    c.args(args);
}
