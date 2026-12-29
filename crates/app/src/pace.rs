//! Keeps things that are done again and again from taking too much time.

use eframe::egui::Context;
use std::time::{Duration, Instant};

/// When something may be done again. That is at least some time after the last
/// time, and more if it takes long: at most a tenth of the time goes into it.
#[derive(Debug, Default)]
pub struct Pace {
    next: Option<Instant>,
}

impl Pace {
    /// Whether it may be done now. Otherwise the window wakes up when it may.
    pub fn is_due(&self, ctx: &Context) -> bool {
        let wait = self.next.map_or(Duration::ZERO, |next| next.saturating_duration_since(Instant::now()));
        if !wait.is_zero() {
            ctx.request_repaint_after(wait);
        }
        wait.is_zero()
    }

    /// Call when it is done.
    pub fn done(&mut self, started: Instant, least: Duration) {
        self.next = Some(started + least.max(started.elapsed() * 10));
    }
}
