//! Drives the window through the motions that have to be smooth and times every frame.

use crate::disk::Disk;
use crate::layout::follow;
use std::fmt::Write as _;
use std::time::Instant;

const PHASE_SECONDS: f32 = 4.0;
const PHASES: [&str; 4] = ["Zooming", "Scrolling", "Resizing", "Pointing"];

pub struct Measure {
    phase: usize,
    started: Instant,
    last: Option<Instant>,
    steps: u32,
    frames: [Vec<Frame>; PHASES.len()],
}

#[derive(Clone, Copy)]
struct Frame {
    /// Milliseconds since the previous frame.
    interval: f32,
    /// Milliseconds of work for this program, without waiting for the screen.
    work: f32,
}

/// What the window should do this frame.
#[derive(Default)]
pub struct Drive {
    pub go: Option<u32>,
    pub scroll: Option<f32>,
    pub width: Option<f32>,
    /// Position within the treemap, 0 to 1.
    pub pointer: Option<(f32, f32)>,
}

pub struct Report {
    pub rows: Vec<(&'static str, usize, [f32; 4])>,
    pub setting: String,
}

impl Measure {
    pub fn new() -> Self {
        Self { phase: 0, started: Instant::now(), last: None, steps: 0, frames: Default::default() }
    }

    pub fn progress(&self) -> &'static str {
        PHASES[self.phase.min(PHASES.len() - 1)]
    }

    /// Call once per frame. Gives nothing when the test is over.
    pub fn step(&mut self, work: f32, disk: &Disk, location: u32, rows: usize) -> Option<Drive> {
        let now = Instant::now();
        if let Some(last) = self.last.replace(now) {
            let interval = (now - last).as_secs_f32() * 1000.0;
            self.frames[self.phase].push(Frame { interval, work: work * 1000.0 });
        }
        let t = self.started.elapsed().as_secs_f32();
        if t >= PHASE_SECONDS {
            self.phase += 1;
            self.started = now;
            self.last = None;
            self.steps = 0;
            if self.phase == PHASES.len() {
                return None;
            }
        }
        let mut drive = Drive::default();
        match self.phase {
            0 => {
                // Into the largest folder four times, then back out.
                let step = (t / 0.33) as u32;
                if step > self.steps {
                    self.steps = step;
                    drive.go = if step % 8 < 4 {
                        largest_folder(disk, location)
                    } else {
                        crate::outwards(disk, location)
                    };
                }
            }
            1 => {
                drive.go = (location != disk.tree.root).then_some(disk.tree.root);
                let length = rows as f32 * 26.0;
                drive.scroll = Some((t * 4000.0) % length.max(1.0));
            }
            2 => drive.width = Some(0.75 + 0.25 * (t * 3.0).cos()),
            _ => drive.pointer = Some((0.5 + 0.45 * (t * 2.3).sin(), 0.5 + 0.45 * (t * 3.1).cos())),
        }
        Some(drive)
    }

    pub fn report(&self, setting: String) -> Report {
        let rows = PHASES.iter().zip(&self.frames).map(|(name, frames)| {
            let at = |of: fn(&Frame) -> f32, q: f32| {
                let mut v: Vec<f32> = frames.iter().map(of).collect();
                v.sort_by(f32::total_cmp);
                v.get(((v.len() as f32 * q) as usize).min(v.len().saturating_sub(1))).copied().unwrap_or(0.0)
            };
            let values = [
                at(|f| f.interval, 0.5),
                at(|f| f.interval, 0.99),
                at(|f| f.interval, 1.0),
                at(|f| f.work, 0.99),
            ];
            (*name, frames.len(), values)
        });
        Report { rows: rows.collect(), setting }
    }
}

fn largest_folder(disk: &Disk, location: u32) -> Option<u32> {
    let inside = follow(disk, location);
    disk.tree.children(inside).filter(|&c| disk.is_folder(c)).max_by_key(|&c| disk.bytes(c))
}

impl Report {
    pub const COLUMNS: [&str; 6] = ["", "Frames", "Typical", "99% within", "Slowest", "Work, 99%"];

    pub fn text(&self) -> String {
        let mut out = format!(
            "Files Explorer {} smoothness test, milliseconds between frames\n{}\n",
            env!("CARGO_PKG_VERSION"),
            self.setting
        );
        for c in Self::COLUMNS {
            let _ = write!(out, "{c:>12}");
        }
        for (name, frames, values) in &self.rows {
            let _ = write!(out, "\n{name:>12}{frames:>12}");
            for v in values {
                let _ = write!(out, "{v:>12.1}");
            }
        }
        out.push('\n');
        out
    }
}
