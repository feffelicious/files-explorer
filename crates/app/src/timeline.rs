//! Writes down what the graphics library says during the start, and when, to
//! see where the time goes: `files-explorer --time-start`.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::thread::ThreadId;
use std::time::Instant;

pub const RESULT: &str = "files-explorer-start.txt";

/// Steps that take less than this many milliseconds are left out.
const SHORT: f32 = 1.0;

struct Timeline {
    started: Instant,
    said: Mutex<Vec<(ThreadId, f32, String)>>,
}

static TIMELINE: OnceLock<Timeline> = OnceLock::new();

impl log::Log for Timeline {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        let at = self.started.elapsed().as_secs_f32() * 1000.0;
        let text = format!("{}: {}", record.target(), record.args());
        let text = text.lines().next().unwrap_or_default().chars().take(120).collect();
        let thread = std::thread::current().id();
        self.said.lock().unwrap_or_else(PoisonError::into_inner).push((thread, at, text));
    }

    fn flush(&self) {}
}

pub fn begin(started: Instant) {
    let timeline = TIMELINE.get_or_init(|| Timeline { started, said: Mutex::default() });
    if log::set_logger(timeline).is_ok() {
        log::set_max_level(log::LevelFilter::Trace);
    }
}

/// What took long in each thread, between one message and the next.
pub fn report() -> String {
    let mut text = String::new();
    let Some(timeline) = TIMELINE.get() else { return text };
    let said = timeline.said.lock().unwrap_or_else(PoisonError::into_inner);
    let mut last: HashMap<ThreadId, (f32, &str)> = HashMap::new();
    for (thread, at, what) in said.iter() {
        let (from, before) = last.insert(*thread, (*at, what)).unwrap_or((0.0, "the start"));
        if at - from >= SHORT {
            let _ = writeln!(text, "{from:.0} to {at:.0}, {:.1} ms in {thread:?}", at - from);
            let _ = writeln!(text, "    after  {before}\n    before {what}");
        }
    }
    text
}
