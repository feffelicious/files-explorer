//! Things that are worked out in the background.

use crate::disk::News;
use crate::pace::Pace;
use eframe::egui;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

/// How often it is worked out again while the drive is in use.
const EVERY: Duration = Duration::from_secs(2);
/// The same for what is not looked at closely.
const SELDOM: Duration = Duration::from_secs(60);

/// Something worked out in the background. Until it is ready the last one stays.
pub struct Later<K, T> {
    key: Option<K>,
    pub value: Option<T>,
    job: Option<(Receiver<T>, Instant)>,
    /// The drive has changed since.
    outdated: bool,
    pace: Pace,
    /// When it was worked out the last time, and how many times for this key.
    last: Option<Instant>,
    times: u32,
}

/// More and more seldom. Most of what happens at first is that the app catches
/// up with what has changed since the last time it was open.
fn pause(times: u32) -> Duration {
    (EVERY * 2u32.pow(times.min(6))).min(SELDOM)
}

impl<K, T> Default for Later<K, T> {
    fn default() -> Self {
        Self {
            key: None,
            value: None,
            job: None,
            outdated: false,
            pace: Pace::default(),
            last: None,
            times: 0,
        }
    }
}

impl<K: Copy + PartialEq, T: Send + 'static> Later<K, T> {
    /// `key` tells when to work it out again.
    pub fn get(
        &mut self,
        ctx: &egui::Context,
        key: K,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Option<&T> {
        self.get_after(ctx, key, Duration::ZERO, work)
    }

    /// The same for what only has to be about right.
    pub fn get_roughly(
        &mut self,
        ctx: &egui::Context,
        key: K,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Option<&T> {
        self.get_after(ctx, key, pause(self.times), work)
    }

    fn get_after(
        &mut self,
        ctx: &egui::Context,
        key: K,
        pause: Duration,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Option<&T> {
        let is_due = || {
            let wait = self.last.map_or(Duration::ZERO, |last| pause.saturating_sub(last.elapsed()));
            if !wait.is_zero() {
                ctx.request_repaint_after(wait);
            }
            wait.is_zero() && self.pace.is_due(ctx)
        };
        let again = self.outdated && self.job.is_none() && is_due();
        if self.key != Some(key) || again {
            self.times = if self.key == Some(key) { self.times + 1 } else { 1 };
            self.last = Some(Instant::now());
            self.key = Some(key);
            self.outdated = false;
            let (send, receive) = channel();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let _ = send.send(work());
                ctx.request_repaint();
            });
            self.job = Some((receive, Instant::now()));
        }
        self.receive();
        self.value.as_ref()
    }

    fn receive(&mut self) {
        if let Some((value, started)) = self.job.as_ref().and_then(|(j, s)| Some((j.try_recv().ok()?, *s))) {
            self.value = Some(value);
            self.job = None;
            self.pace.done(started, EVERY);
        }
    }

    /// Whether what is there is for this key.
    pub fn is_for(&self, key: K) -> bool {
        self.key == Some(key) && self.job.is_none() && self.value.is_some()
    }

    /// The drive has changed. `folder` tells which one a key is about.
    pub fn update(&mut self, news: &News, folder: impl Fn(&K) -> u32) {
        // Whatever is ready by now is from before.
        self.receive();
        self.outdated |= self.key.as_ref().is_some_and(|key| news.is_about(folder(key)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_only_about_right_is_worked_out_less_and_less() {
        let (ctx, mut later) = (egui::Context::default(), Later::<u32, u32>::default());
        let look = |later: &mut Later<u32, u32>, closely: bool, result: u32| {
            for _ in 0..200 {
                let work = move || result;
                if closely {
                    later.get(&ctx, 1, work)
                } else {
                    later.get_roughly(&ctx, 1, work)
                };
                if later.is_for(1) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            later.value
        };
        let back = |later: &mut Later<u32, u32>, seconds| {
            later.outdated = true;
            later.pace = Pace::default();
            later.last = Some(Instant::now().checked_sub(Duration::from_secs(seconds)).unwrap());
        };
        assert_eq!(look(&mut later, false, 1), Some(1));
        // Nothing has changed.
        back(&mut later, 100);
        later.outdated = false;
        assert_eq!(look(&mut later, false, 2), Some(1));
        back(&mut later, 3);
        assert_eq!(look(&mut later, false, 3), Some(1));
        back(&mut later, 5);
        assert_eq!(look(&mut later, false, 4), Some(4));
        // The next time it takes longer, unless somebody looks closely.
        back(&mut later, 5);
        assert_eq!(look(&mut later, false, 5), Some(4));
        assert_eq!(look(&mut later, true, 6), Some(6));
        assert_eq!([1, 2, 4, 5, 90].map(|times| pause(times).as_secs()), [4, 8, 32, 60, 60]);
    }
}
